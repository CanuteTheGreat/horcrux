//! Import a disk image into a VM (Proxmox `qm disk import` / `import-from`).
//!
//! `POST /api/vms/:id/import-disk {"source": "<http(s) URL or path>"}`
//! replaces the (stopped) VM's first disk with the given cloud image or
//! disk image, converted to qcow2 and grown to at least the VM's disk size.
//! This is how a VM gets an operating system from a cloud image (CirrOS,
//! Debian/Ubuntu/Alpine genericcloud qcow2, ...).
//!
//! Safety:
//! - local sources must live under `<data_dir>/images` or a storage pool's
//!   directory, so the API can't be used to read arbitrary host files;
//! - the source format is probed once with `qemu-img info` and then passed
//!   explicitly (`-f`), and images that would make qemu-img read another
//!   file are refused: a backing file, a qcow2 external data file, or VMDK
//!   extents other than the image itself (a crafted image could otherwise
//!   copy a host file into the VM's disk);
//! - URL sources may not point at the node itself or at link-local
//!   addresses (cloud metadata at 169.254.169.254, `fd00:ec2::254`): the
//!   check covers literal IPs, every address a host name resolves to (the
//!   connection only uses checked addresses, so DNS rebinding can't slip
//!   past it) and every redirect hop, so a VM-modify user can't make the node
//!   fetch its own localhost-only services or instance credentials into a VM
//!   disk. LAN mirrors (RFC 1918 / ULA addresses) stay allowed;
//! - the conversion writes a temporary file next to the disk and renames it
//!   over the old disk only when complete, so a failure (disk full, bad
//!   image, server killed mid-import) leaves the VM's old disk intact and
//!   no temporary file behind.
use crate::error::ApiError;
use crate::AppState;
use axum::{
    extract::{Path, State},
    routing::post,
    Json, Router,
};
use horcrux_common::{VmConfig, VmHypervisor};
use serde::Deserialize;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

const FORMATS: &[&str] = &["qcow2", "raw", "vmdk", "vdi", "vhdx", "vpc", "qed"];

/// Disk import route. Also, once at startup, undoes guest holds left by an
/// operation the API was killed in the middle of (see `vm::hold`).
pub fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    let vms = state.vm_manager.clone();
    tokio::spawn(async move {
        let recovered = crate::vm::hold::recover(&vms).await;
        if !recovered.is_empty() {
            tracing::warn!("Recovered guests after an interrupted operation: {recovered:?}");
        }
    });
    Router::new()
        .route("/api/vms/:id/import-disk", post(import_disk))
        .route("/api/vms/import/image/preview", post(preview_image))
}

#[derive(Deserialize)]
pub struct ImportDiskRequest {
    pub source: String,
    #[serde(default = "hyperv_default")]
    pub hyperv: bool,
}

fn hyperv_default() -> bool {
    horcrux_common::import_schema::HYPERV_DEFAULT
}

/// Directory local import sources may come from (besides storage pools):
/// `HORCRUX_IMAGE_DIR`, default `<data_dir>/images`.
pub fn image_dir(data_dir: &FsPath) -> PathBuf {
    std::env::var("HORCRUX_IMAGE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data_dir.join("images"))
}

/// Whether `source` (canonical) lies inside one of `roots`.
pub fn allowed_local_source(source: &FsPath, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .any(|r| source.starts_with(&r) && source != r)
}

/// Format of a probed image, refusing unknown formats and every way an image
/// can make qemu-img read a second file: a backing file, a qcow2 external
/// data file (`data_file`), or a VMDK descriptor whose extents are other
/// files (`RW 2048 FLAT "/etc/shadow" 0`). Without the last two checks an
/// upload or URL of a few hundred bytes would copy any host file qemu-img can
/// open into the VM's disk.
pub fn checked_format(info: &serde_json::Value) -> Result<String, String> {
    if info.get("backing-filename").is_some() || info.get("full-backing-filename").is_some() {
        return Err("images with a backing file can't be imported".into());
    }
    let fmt = info["format"].as_str().unwrap_or_default();
    if !FORMATS.contains(&fmt) {
        return Err(format!("unsupported image format {fmt:?}"));
    }
    let specific = &info["format-specific"]["data"];
    if specific.get("data-file").is_some() {
        return Err("images with an external data file can't be imported".into());
    }
    if fmt == "vmdk" {
        // A single-file VMDK (monolithicSparse, streamOptimized) has exactly
        // one extent: the image itself.
        let own = info["filename"].as_str();
        let extents = specific["extents"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if own.is_none()
            || extents.is_empty()
            || extents.iter().any(|e| e["filename"].as_str() != own)
        {
            return Err("only single-file VMDK images can be imported".into());
        }
    }
    Ok(fmt.to_string())
}

/// A qcow2 image whose compression type this host's qemu-img was built
/// without (`unknown compression type: 1` = zstd, the libvirt/virt-manager
/// default on some distros) fails with a message that names neither zstd nor
/// the fix: say what is missing instead.
pub fn qemu_img_error(op: &str, stderr: &str) -> String {
    let e = stderr.trim();
    if e.to_ascii_lowercase().contains("unknown compression type") {
        return format!(
            "qemu-img lacks zstd support: this image is compressed with zstd and the qemu-img on this host was built without it (install app-emulation/qemu with USE=zstd). qemu-img {op}: {e}"
        );
    }
    format!("qemu-img {op}: {e}")
}

/// Arguments for the read-only verification `qemu-img compare` of two qcow2 images. `-U`
/// (`--force-share`) opens both images without taking the write lock a running VM holds on its
/// disk, so verifying an in-use imported copy (or a source a domain still has open) does not fail
/// with "Failed to get shared \"write\" lock"; a compare never writes either image.
pub fn compare_args<'a>(a: &'a str, b: &'a str) -> [&'a str; 8] {
    ["compare", "-U", "-f", "qcow2", "-F", "qcow2", a, b]
}

pub async fn verified_image(
    src: &str,
    fmt: &str,
    dst: &FsPath,
    report: &(dyn Fn(f32) + Sync),
) -> Result<(), ApiError> {
    let d = dst.to_string_lossy();
    convert_with_progress(fmt, src, &d, report).await?;
    qemu_img(&["compare", "-U", "-f", fmt, "-F", "qcow2", src, &d]).await?;
    tokio::fs::File::open(dst).await?.sync_all().await?;
    report(1.0);
    Ok(())
}

/// The longest an image import may take: the client waits this long for a convert or compare.
const IMAGE_SECS: u64 = 4 * 3600 + 600;

/// `qemu-img convert` of an import, with the percentage the tool prints: the helper sends it as it goes (interim frames; in process
/// the same code reads the tool's output) and `report` gets it as a fraction (0 to 1) on the import page and in the job the
/// command line shows.
async fn convert_with_progress(
    fmt: &str,
    src: &str,
    dst: &str,
    report: &(dyn Fn(f32) + Sync),
) -> Result<(), ApiError> {
    use horcrux_helper::client;
    let mut op = typed_op(&["convert", "-f", fmt, "-O", "qcow2", src, dst])?;
    if let horcrux_helper::proto::Op::ImageConvert { progress, .. } = &mut op {
        *progress = true;
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<f32>();
    let job = tokio::task::spawn_blocking(move || {
        client::backend().call_progress(
            op,
            std::time::Duration::from_secs(IMAGE_SECS),
            Some(Box::new(move |p| {
                let _ = tx.send(p);
            })),
        )
    });
    // the channel closes when the call ends (the sink is dropped with it)
    while let Some(p) = rx.recv().await {
        report((p / 100.0).clamp(0.0, 1.0));
    }
    job.await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(|e| ApiError::Internal(qemu_img_error("convert", &e.to_string())))?;
    Ok(())
}

/// One `qemu-img` request of the import page, as a typed operation: the helper daemon runs it (its own checks apply), a root API
/// runs the same code in this process with the tool's own answers. Only the argument layouts the import uses are known.
pub async fn qemu_img(args: &[&str]) -> Result<String, ApiError> {
    use horcrux_helper::client;
    let op = typed_op(args)?;
    let verb = args[0].to_string();
    use horcrux_helper::proto::Op;
    let long = matches!(op, Op::ImageConvert { .. } | Op::ImageCompare { .. });
    let result = tokio::task::spawn_blocking(move || {
        if long {
            client::backend().call_within(op, std::time::Duration::from_secs(IMAGE_SECS))
        } else {
            client::backend().call(op)
        }
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|e| ApiError::Internal(qemu_img_error(&verb, &e.to_string())))?;
    Ok(result["text"].as_str().unwrap_or_default().to_owned())
}

/// The typed operation of one of the `qemu-img` argument layouts the import uses.
fn typed_op(args: &[&str]) -> Result<horcrux_helper::proto::Op, ApiError> {
    use horcrux_helper::proto::{AbsPath, ImageFormat, Op, SourceFormat};
    let path = |s: &str| AbsPath::new(s).map_err(|e| ApiError::BadRequest(e.to_string()));
    let format = |s: &str| {
        serde_json::from_value::<SourceFormat>(serde_json::Value::String(s.into()))
            .map_err(|_| ApiError::BadRequest(format!("unsupported image format {s:?}")))
    };
    Ok(match args {
        ["info", "--output=json", src] => Op::ImageInfo { path: path(src)? },
        ["compare", "-U", "-f", fmt, "-F", "qcow2", src, dst] => Op::ImageCompare {
            src: path(src)?,
            dst: path(dst)?,
            format: format(fmt)?,
        },
        ["convert", "-f", fmt, "-O", "qcow2", src, dst] => Op::ImageConvert {
            src: path(src)?,
            dst: path(dst)?,
            format: ImageFormat::Qcow2,
            src_format: Some(format(fmt)?),
            vm_id: None,
            from_snapshot: None,
            progress: false,
        },
        ["resize", "-f", "qcow2", dst, size] => Op::ImageResize {
            path: path(dst)?,
            format: ImageFormat::Qcow2,
            size_bytes: size
                .strip_suffix('G')
                .and_then(|s| s.parse::<u64>().ok())
                .and_then(|n| n.checked_mul(1 << 30))
                .ok_or_else(|| ApiError::BadRequest("invalid disk size".into()))?,
        },
        _ => return Err(ApiError::BadRequest("unsupported image operation".into())),
    })
}

/// Removes the temporary files on every exit path.
pub struct TempFiles(pub Vec<PathBuf>);
impl Drop for TempFiles {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Why a URL source may not be fetched from `ip`, if it may not: the node
/// itself (loopback, `0.0.0.0/8`, unspecified), link-local (cloud metadata
/// lives at 169.254.169.254), AWS's IPv6 metadata address, multicast and
/// broadcast. IPv4-mapped and NAT64 (`64:ff9b::/96`) forms are judged by the
/// IPv4 address they carry.
pub fn refused_ip(ip: std::net::IpAddr) -> Option<&'static str> {
    const AWS_METADATA_V6: std::net::Ipv6Addr =
        std::net::Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254);
    use std::net::{IpAddr, Ipv4Addr};
    let v4 = |a: Ipv4Addr| {
        if a.is_loopback() || a.octets()[0] == 0 {
            Some("the node itself")
        } else if a.is_link_local() {
            Some("a link-local (cloud metadata) address")
        } else if a.is_multicast() || a.is_broadcast() {
            Some("a multicast/broadcast address")
        } else {
            None
        }
    };
    match ip {
        IpAddr::V4(a) => v4(a),
        IpAddr::V6(a) => {
            if let Some(m) = a.to_ipv4_mapped() {
                return v4(m);
            }
            let seg = a.segments();
            if seg[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return v4(Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    seg[6] as u8,
                    (seg[7] >> 8) as u8,
                    seg[7] as u8,
                ));
            }
            if a.is_loopback() || a.is_unspecified() {
                Some("the node itself")
            } else if seg[0] & 0xffc0 == 0xfe80 || a == AWS_METADATA_V6 {
                Some("a link-local (cloud metadata) address")
            } else if a.is_multicast() {
                Some("a multicast/broadcast address")
            } else {
                None
            }
        }
    }
}

/// Why `url` may not be fetched, if it may not: only http(s), and a literal
/// IP host must pass [`refused_ip`]. Host names are checked when they are
/// resolved ([`GuardedResolver`]).
pub fn refused_url(url: &reqwest::Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Some(format!("{url}: only http(s) sources can be imported"));
    }
    let ip = match url.host() {
        Some(url::Host::Ipv4(a)) => std::net::IpAddr::V4(a),
        Some(url::Host::Ipv6(a)) => std::net::IpAddr::V6(a),
        Some(url::Host::Domain(_)) => return None,
        None => return Some(format!("{url}: no host")),
    };
    refused_ip(ip).map(|why| format!("{url}: refusing to download from {why}"))
}

/// Resolves host names like the system resolver but hands reqwest only
/// addresses that pass [`refused_ip`], so the address checked is the
/// address connected to.
struct GuardedResolver;
impl reqwest::dns::Resolve for GuardedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(resolve_guarded(name.as_str().to_string()))
    }
}

async fn resolve_guarded(
    host: String,
) -> Result<reqwest::dns::Addrs, Box<dyn std::error::Error + Send + Sync>> {
    let all: Vec<std::net::SocketAddr> =
        tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
    let ok: Vec<std::net::SocketAddr> = all
        .iter()
        .copied()
        .filter(|a| refused_ip(a.ip()).is_none())
        .collect();
    if ok.is_empty() {
        let why = all
            .first()
            .and_then(|a| refused_ip(a.ip()))
            .unwrap_or("no address");
        return Err(format!("{host} resolves to {why}; refusing to download").into());
    }
    Ok(Box::new(ok.into_iter()))
}

/// `e` and its causes, so a refused redirect or resolution says why.
pub fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    msg
}

/// HTTP client for URL sources: guarded resolution, and every redirect hop
/// re-checked with [`refused_url`] (at most 10 hops). Shared with the ISO
/// library's URL downloads (`vm_hw`).
///
/// System proxies (`HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`) are ignored: a
/// proxied request hands the host *name* to the proxy, which resolves and
/// connects on its own, so [`GuardedResolver`] would never see it and a
/// name for the node's loopback services or the cloud metadata address
/// would be fetched by the proxy. Pre-checking the name here wouldn't
/// help either - the proxy resolves it again and may get another answer.
/// Downloads always connect directly from the node.
pub fn download_client() -> reqwest::Result<reqwest::Client> {
    download_client_with(false)
}

/// [`download_client`], optionally accepting self-signed certificates (an
/// ESXi host); the address guards stay.
pub fn download_client_with(accept_invalid_certs: bool) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        // An honest client name: download hosts that put an anti-bot check (Anubis on
        // fedorapeople.org) in front of their files answer a request with NO User-Agent
        // with an HTML challenge page and status 200 instead of the file.
        .user_agent(concat!("horcrux-api/", env!("CARGO_PKG_VERSION")))
        .danger_accept_invalid_certs(accept_invalid_certs)
        .no_proxy()
        .dns_resolver(Arc::new(GuardedResolver))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error("too many redirects")
            } else if let Some(why) = refused_url(attempt.url()) {
                attempt.error(why)
            } else {
                attempt.follow()
            }
        }))
        .build()
}

pub async fn download(url: &str, to: &FsPath) -> Result<(), ApiError> {
    use tokio::io::AsyncWriteExt;
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| ApiError::BadRequest(format!("download {url}: {e}")))?;
    if let Some(why) = refused_url(&parsed) {
        return Err(ApiError::Forbidden(why));
    }
    let client = download_client().map_err(|e| ApiError::Internal(format!("http client: {e}")))?;
    let mut resp = client
        .get(parsed)
        .send()
        .await
        .map_err(|e| ApiError::BadRequest(format!("download {url}: {}", error_chain(&e))))?;
    if !resp.status().is_success() {
        return Err(ApiError::BadRequest(format!(
            "download {url}: HTTP {}",
            resp.status()
        )));
    }
    let mut f = tokio::fs::File::create(to).await?;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| ApiError::BadRequest(format!("download {url}: {e}")))?
    {
        f.write_all(&chunk).await?;
    }
    f.flush().await?;
    f.sync_all().await?;
    Ok(())
}

fn bad_image(message: impl std::fmt::Display) -> ApiError {
    ApiError::BadRequest(message.to_string())
}

fn export_disk(root: &FsPath) -> Result<PathBuf, ApiError> {
    let files = |name: &str| -> Result<Vec<PathBuf>, ApiError> {
        let dir = root.join(name);
        if dir.is_symlink() {
            return Err(bad_image(
                "use a self-contained Hyper-V export without links",
            ));
        }
        std::fs::read_dir(dir)
            .map_err(|e| bad_image(format!("export needs {name}: {e}")))?
            .map(|entry| {
                let path = entry.map_err(bad_image)?.path();
                if path.is_symlink() || !path.is_file() {
                    return Err(bad_image("use a flat Hyper-V export without links"));
                }
                Ok(path)
            })
            .collect()
    };
    let configs = files("Virtual Machines")?;
    let extension = |p: &PathBuf| {
        p.extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase()
    };
    if configs
        .iter()
        .filter(|p| matches!(extension(p).as_str(), "vmcx" | "xml"))
        .count()
        != 1
    {
        return Err(bad_image(
            "select an export with exactly one VM configuration (.vmcx or .xml)",
        ));
    }
    if root.join("Snapshots").try_exists().map_err(bad_image)? && !files("Snapshots")?.is_empty() {
        return Err(bad_image("merge Hyper-V checkpoints and export again"));
    }
    let disks = files("Virtual Hard Disks")?;
    if disks.len() != 1 || !matches!(extension(&disks[0]).as_str(), "vhd" | "vhdx") {
        return Err(bad_image(
            "export one standalone VHD or VHDX without checkpoints, or select a disk directly",
        ));
    }
    Ok(disks[0].clone())
}

async fn local_image(state: &AppState, req: &ImportDiskRequest) -> Result<PathBuf, ApiError> {
    let p = std::fs::canonicalize(&req.source)
        .map_err(|e| bad_image(format!("source {}: {e}", req.source)))?;
    let mut roots = vec![image_dir(&state.config.paths.data_dir)];
    roots.extend(
        state
            .storage_manager
            .list_pools()
            .await
            .into_iter()
            .filter(|p| p.path.starts_with('/'))
            .map(|p| PathBuf::from(p.path)),
    );
    if !allowed_local_source(&p, &roots) {
        return Err(ApiError::Forbidden(format!(
            "put the source under {} or a storage pool directory",
            roots[0].display()
        )));
    }
    if req.hyperv && p.is_dir() {
        return export_disk(&p);
    }
    if !p.is_file() {
        return Err(bad_image(
            "select an image file or choose Hyper-V for an export directory",
        ));
    }
    Ok(p)
}

fn validate_image(info: &serde_json::Value, hyperv: bool) -> Result<String, ApiError> {
    let fmt = checked_format(info).map_err(ApiError::BadRequest)?;
    if hyperv && !matches!(fmt.as_str(), "vpc" | "vhdx") {
        return Err(bad_image("Hyper-V needs a standalone VHD or VHDX disk"));
    }
    Ok(fmt)
}

async fn preview_image(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ImportDiskRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let path = local_image(&state, &req).await?;
    let info =
        serde_json::from_str(&qemu_img(&["info", "--output=json", &path.to_string_lossy()]).await?)
            .map_err(bad_image)?;
    let format = validate_image(&info, req.hyperv)?;
    Ok(Json(
        serde_json::json!({"source":path,"format":format,"virtual_size":info["virtual-size"],"warning":"Only disk zero is replaced. Configure CPU, memory, firmware and networking on the stopped target VM."}),
    ))
}

async fn import_disk(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ImportDiskRequest>,
) -> Result<Json<VmConfig>, ApiError> {
    let vm = state.vm_manager.get_vm(&id).await?;
    if vm.hypervisor != VmHypervisor::Qemu {
        return Err(ApiError::BadRequest(
            "disk import is for QEMU VMs".to_string(),
        ));
    }
    if crate::vm::qemu::QemuManager::process_running(&vm.id) {
        return Err(ApiError::Conflict(format!(
            "VM {id} is running; stop it before importing a disk"
        )));
    }
    let disk0 = vm
        .disks
        .first()
        .ok_or_else(|| ApiError::BadRequest(format!("VM {id} has no disk")))?
        .path
        .clone();
    // A first disk on RBD: the converted image goes straight into the RBD
    // image; scratch files live in the VM storage directory.
    let rbd_disk = crate::vm::rbd::is_rbd(&disk0).then(|| disk0.clone());
    let disk = if rbd_disk.is_some() {
        crate::vm::rbd::anchor_path(&state.config.paths.vm_storage, &id)
    } else {
        PathBuf::from(&disk0)
    };
    let dir = disk
        .parent()
        .ok_or_else(|| ApiError::Internal("disk has no directory".into()))?;
    let tmp_src = dir.join(format!(".{id}.import-src.tmp"));
    let tmp_out = dir.join(format!(".{id}.import.qcow2.tmp"));
    let _cleanup = TempFiles(vec![tmp_src.clone(), tmp_out.clone()]);

    let source: PathBuf = if req.source.starts_with("http://") || req.source.starts_with("https://")
    {
        download(&req.source, &tmp_src).await?;
        tmp_src.clone()
    } else {
        local_image(&state, &req).await?
    };

    let src = source.to_string_lossy().to_string();
    let info: serde_json::Value =
        serde_json::from_str(&qemu_img(&["info", "--output=json", &src]).await?)
            .map_err(|e| ApiError::Internal(format!("qemu-img info: {e}")))?;
    let fmt = validate_image(&info, req.hyperv)?;
    let out = tmp_out.to_string_lossy().to_string();
    if let Some(rbd_path) = rbd_disk {
        let virtual_size = info["virtual-size"].as_u64().unwrap_or(0);
        let bytes = virtual_size.max(vm.disk_size.saturating_mul(1024 * 1024 * 1024));
        let mib = bytes.div_ceil(1 << 20);
        let fmt_typed = serde_json::from_value::<horcrux_helper::proto::SourceFormat>(
            serde_json::Value::String(fmt.clone()),
        )
        .map_err(|_| ApiError::BadRequest(format!("unsupported image format {fmt:?}")))?;
        crate::vm::rbd::import_disk(&rbd_path, &source, fmt_typed, mib)
            .await
            .map_err(|e| ApiError::Internal(qemu_img_error("convert", &e.to_string())))?;
        tracing::info!("VM {id}: imported disk from {} into {rbd_path}", req.source);
        return Ok(Json(state.vm_manager.get_vm(&id).await?));
    }
    qemu_img(&["convert", "-f", &fmt, "-O", "qcow2", &src, &out]).await?;
    let virtual_size = info["virtual-size"].as_u64().unwrap_or(0);
    let wanted = vm.disk_size.saturating_mul(1024 * 1024 * 1024);
    if wanted > virtual_size {
        qemu_img(&["resize", "-f", "qcow2", &out, &format!("{}G", vm.disk_size)]).await?;
    }
    // fsync the new image before it replaces the old one.
    tokio::fs::File::open(&tmp_out).await?.sync_all().await?;
    tokio::fs::rename(&tmp_out, &disk).await?;
    tracing::info!("VM {id}: imported disk from {}", req.source);
    Ok(Json(state.vm_manager.get_vm(&id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn standalone_formats_and_hyperv_export() {
        let d = std::env::temp_dir().join(format!("hx-export-{}", std::process::id()));
        let disks = d.join("Virtual Hard Disks");
        let configs = d.join("Virtual Machines");
        std::fs::create_dir_all(&disks).unwrap();
        std::fs::create_dir_all(&configs).unwrap();
        // Layout stand-in, not a Windows-generated binary configuration.
        std::fs::write(
            configs.join("2B91FEB3-F1E0-4FFF-B8BE-29CED892A95A.vmcx"),
            b"opaque fixture",
        )
        .unwrap();
        for fmt in ["qcow2", "raw", "vmdk", "vpc", "vhdx"] {
            let path = disks.join(format!("guest.{fmt}"));
            qemu_img_create(&["-f", fmt], &path);
            let info = qemu_img_info(&path);
            assert_eq!(validate_image(&info, false).unwrap(), fmt);
            assert_eq!(
                validate_image(&info, true).is_ok(),
                matches!(fmt, "vpc" | "vhdx")
            );
            if fmt == "vhdx" {
                assert_eq!(export_disk(&d).unwrap(), path);
                std::fs::write(disks.join("checkpoint.avhdx"), b"").unwrap();
                assert!(export_disk(&d).is_err());
            }
            let out = d.join("result.qcow2");
            let status = std::process::Command::new("qemu-img")
                .args(["convert", "-f", fmt, "-O", "qcow2"])
                .arg(&path)
                .arg(&out)
                .status()
                .unwrap();
            assert!(status.success());
            assert_eq!(qemu_img_info(&out)["virtual-size"], info["virtual-size"]);
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    use serde_json::json;

    #[test]
    fn backing_files_and_unknown_formats_are_refused() {
        assert_eq!(
            checked_format(&json!({"format": "qcow2"})).unwrap(),
            "qcow2"
        );
        assert_eq!(checked_format(&json!({"format": "raw"})).unwrap(), "raw");
        assert!(
            checked_format(&json!({"format": "qcow2", "backing-filename": "/etc/shadow"})).is_err()
        );
        assert!(checked_format(&json!({"format": "qcow2", "full-backing-filename": "x"})).is_err());
        assert!(checked_format(&json!({"format": "vvfat"})).is_err());
        assert!(checked_format(&json!({})).is_err());
    }

    #[test]
    fn external_data_files_and_foreign_vmdk_extents_are_refused() {
        let qcow2 = |data: serde_json::Value| {
            json!({"format": "qcow2", "filename": "/i/a",
                   "format-specific": {"type": "qcow2", "data": data}})
        };
        assert!(checked_format(&qcow2(json!({"compat": "1.1"}))).is_ok());
        assert!(checked_format(&qcow2(json!({"data-file": "/etc/shadow"}))).is_err());
        let vmdk = |extents: serde_json::Value| {
            json!({"format": "vmdk", "filename": "/i/a.vmdk",
                   "format-specific": {"type": "vmdk", "data": {"extents": extents}}})
        };
        assert_eq!(
            checked_format(&vmdk(json!([{"filename": "/i/a.vmdk"}]))).unwrap(),
            "vmdk"
        );
        assert!(checked_format(&vmdk(json!([{"filename": "/etc/shadow"}]))).is_err());
        assert!(checked_format(&vmdk(
            json!([{"filename": "/i/a.vmdk"}, {"filename": "/etc/shadow"}])
        ))
        .is_err());
        assert!(checked_format(&vmdk(json!([]))).is_err(), "no extent info");
        assert!(checked_format(&json!({"format": "vmdk", "filename": "/i/a.vmdk"})).is_err());
        let mut no_name = vmdk(json!([{"filename": "/i/a.vmdk"}]));
        no_name.as_object_mut().unwrap().remove("filename");
        assert!(checked_format(&no_name).is_err());
    }

    #[test]
    fn zstd_qcow2_on_a_qemu_without_zstd_gets_a_clear_message() {
        let m = qemu_img_error(
            "info",
            "qemu-img: Could not open 'x.qcow2': qcow2: unknown compression type: 1\n",
        );
        assert!(m.starts_with("qemu-img lacks zstd support"), "{m}");
        assert!(m.contains("USE=zstd") && m.contains("unknown compression type: 1"));
        // other failures keep the plain form
        assert_eq!(
            qemu_img_error("info", "Could not open 'x': No such file\n"),
            "qemu-img info: Could not open 'x': No such file"
        );
    }

    fn qemu_img_info(path: &FsPath) -> serde_json::Value {
        let out = std::process::Command::new("qemu-img")
            .args(["info", "--output=json"])
            .arg(path)
            .output()
            .expect("qemu-img");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn qemu_img_create(args: &[&str], path: &FsPath) {
        let st = std::process::Command::new("qemu-img")
            .args(["create", "-q"])
            .args(args)
            .arg(path)
            .arg("1M")
            .status()
            .expect("qemu-img");
        assert!(st.success());
    }

    /// The same checks against what the real qemu-img reports for crafted
    /// images that point at a "host secret" outside the import roots.
    #[test]
    fn real_images_that_read_another_host_file_are_refused() {
        let d = std::env::temp_dir().join(format!("vm-import-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let secret = d.join("secret");
        std::fs::write(&secret, vec![0x5au8; 1 << 20]).unwrap();

        // Ordinary single-file images are still accepted.
        let plain = d.join("plain.qcow2");
        qemu_img_create(&["-f", "qcow2"], &plain);
        assert_eq!(checked_format(&qemu_img_info(&plain)).unwrap(), "qcow2");
        let sparse = d.join("sparse.vmdk");
        qemu_img_create(&["-f", "vmdk"], &sparse);
        assert_eq!(checked_format(&qemu_img_info(&sparse)).unwrap(), "vmdk");

        // qcow2 whose guest data lives in an external file.
        let ext = d.join("ext.qcow2");
        let data = d.join("ext.data");
        let opt = format!("data_file={},data_file_raw=on", data.display());
        qemu_img_create(&["-f", "qcow2", "-o", &opt], &ext);
        let err = checked_format(&qemu_img_info(&ext)).unwrap_err();
        assert!(err.contains("external data file"), "{err}");

        // VMDK descriptor (plain text) whose extent is the secret.
        let desc = d.join("desc.vmdk");
        std::fs::write(
            &desc,
            format!(
                "# Disk DescriptorFile\nversion=1\nCID=fffffffe\nparentCID=ffffffff\n\
                 createType=\"monolithicFlat\"\n\nRW 2048 FLAT \"{}\" 0\n\n\
                 ddb.adapterType = \"ide\"\n",
                secret.display()
            ),
        )
        .unwrap();
        let info = qemu_img_info(&desc);
        assert_eq!(info["format"], "vmdk", "{info}");
        let err = checked_format(&info).unwrap_err();
        assert!(err.contains("single-file VMDK"), "{err}");

        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn url_sources_may_not_reach_the_node_or_metadata() {
        let ip = |s: &str| refused_ip(s.parse().unwrap());
        for bad in [
            "127.0.0.1",
            "127.8.9.10",
            "0.0.0.0",
            "0.1.2.3",
            "169.254.169.254",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fd00:ec2::254",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
        ] {
            assert!(ip(bad).is_some(), "{bad} must be refused");
        }
        for good in [
            "10.0.0.5",
            "192.168.1.10",
            "172.16.0.1",
            "8.8.8.8",
            "fd12:3456::1",
            "2001:db8::1",
            "::ffff:192.168.1.10",
        ] {
            assert_eq!(ip(good), None, "{good} is a normal LAN/internet address");
        }

        let url = |s: &str| refused_url(&reqwest::Url::parse(s).unwrap());
        assert_eq!(url("https://cloud.debian.org/images/x.qcow2"), None);
        assert_eq!(url("http://192.168.1.10:8080/cirros.img"), None);
        assert!(url("http://169.254.169.254/latest/meta-data/").is_some());
        assert!(url("http://[::1]:8006/api").is_some());
        assert!(url("http://2130706433/").is_some(), "decimal 127.0.0.1");
        assert!(url("http://0x7f.1/").is_some(), "hex 127.0.0.1");
        assert!(url("file:///etc/shadow").is_some());
        assert!(url("ftp://example.com/x").is_some());
    }

    #[tokio::test]
    async fn downloads_never_connect_to_refused_addresses() {
        // A listener that records whether anything connected.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let h = hit.clone();
        let srv = tokio::spawn(async move {
            while l.accept().await.is_ok() {
                h.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let to = std::env::temp_dir().join(format!("vm-import-dl-{}", std::process::id()));
        // A literal loopback IP is refused before any request is made.
        let err = download(&format!("http://127.0.0.1:{port}/a.qcow2"), &to)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Forbidden(_)), "{err:?}");
        // A host name resolving to loopback is refused by the resolver.
        let err = download(&format!("http://localhost:{port}/a.qcow2"), &to)
            .await
            .unwrap_err();
        assert!(format!("{err:?}").contains("refusing"), "{err:?}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !hit.load(std::sync::atomic::Ordering::SeqCst),
            "nothing may connect to the node's own services"
        );
        assert!(!to.exists());
        srv.abort();
    }

    /// Set (to anything) in the child process
    /// [`downloads_ignore_system_proxies`] runs itself as.
    const PROXY_CHILD: &str = "HORCRUX_TEST_DOWNLOAD_PROXY_CHILD";

    /// With `HTTP(S)_PROXY`/`ALL_PROXY` pointing at a fake proxy, a host
    /// name for the node itself is still refused and nothing reaches the
    /// proxy (a proxy would resolve the name itself, past the guard). Runs
    /// in a child process so the proxy environment can't leak into other
    /// tests of this binary.
    #[test]
    fn downloads_ignore_system_proxies() {
        if std::env::var_os(PROXY_CHILD).is_some() {
            return proxied_downloads_child();
        }
        use std::io::{Read, Write};
        // The fake proxy: records each request line, answers 200.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = format!("http://{}", l.local_addr().unwrap());
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let s = seen.clone();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let mut got = Vec::new();
                let mut buf = [0u8; 2048];
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&buf[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&got)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                s.lock().unwrap().push(line);
                let _ = c.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "downloads_ignore_system_proxies",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(PROXY_CHILD, "1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env_remove("REQUEST_METHOD");
        for var in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            child.env(var, &proxy);
        }
        let out = child.output().expect("run the proxied child");
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "child failed:\n{log}");
        assert!(log.contains("1 passed"), "child ran nothing:\n{log}");
        let seen = seen.lock().unwrap().clone();
        // Only the control request (a plain client, which does use the
        // environment's proxy) may have reached the fake proxy.
        assert_eq!(
            seen,
            vec!["GET http://proxy-control.invalid/ HTTP/1.1".to_string()],
            "a guarded download went through the proxy:\n{log}"
        );
    }

    fn proxied_downloads_child() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            // Control: the proxy environment is in effect (a default client
            // sends the unresolved .invalid name to the fake proxy).
            let r = reqwest::Client::new()
                .get("http://proxy-control.invalid/")
                .send()
                .await
                .expect("the fake proxy answers the control request");
            assert_eq!(r.status(), 200);

            let to = std::env::temp_dir().join(format!("vm-import-proxy-{}", std::process::id()));
            for url in [
                "http://localhost:18080/canary.qcow2",
                "https://localhost/canary.qcow2",
            ] {
                let err = download(url, &to).await.unwrap_err();
                assert!(format!("{err:?}").contains("refusing"), "{url}: {err:?}");
            }
            // literal metadata address: refused before any request
            let err = download("http://169.254.169.254/latest/meta-data/", &to)
                .await
                .unwrap_err();
            assert!(matches!(err, ApiError::Forbidden(_)), "{err:?}");
            // the client shared with the ISO library refuses the same way
            let err = download_client()
                .unwrap()
                .get("http://localhost/x.iso")
                .send()
                .await
                .unwrap_err();
            assert!(error_chain(&err).contains("refusing"), "{err:?}");
            assert!(!to.exists());
        });
    }

    #[test]
    fn local_sources_must_be_inside_an_allowed_root() {
        let d = std::env::temp_dir().join(format!("vm-import-test-{}", std::process::id()));
        let images = d.join("images");
        std::fs::create_dir_all(&images).unwrap();
        let inside = images.join("a.qcow2");
        std::fs::write(&inside, b"x").unwrap();
        let outside = d.join("b.qcow2");
        std::fs::write(&outside, b"x").unwrap();
        let roots = vec![images.clone()];
        let canon = |p: &PathBuf| std::fs::canonicalize(p).unwrap();
        assert!(allowed_local_source(&canon(&inside), &roots));
        assert!(!allowed_local_source(&canon(&outside), &roots));
        assert!(
            !allowed_local_source(&canon(&images), &roots),
            "the root itself"
        );
        // A ../ escape canonicalizes outside the root.
        let escape = images.join("../b.qcow2");
        assert!(!allowed_local_source(&canon(&escape), &roots));
        assert!(!allowed_local_source(&canon(&inside), &[d.join("missing")]));
        std::fs::remove_dir_all(&d).unwrap();
    }
}

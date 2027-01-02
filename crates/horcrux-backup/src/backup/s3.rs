//! Minimal S3 client (AWS SigV4 over reqwest) for offsite backup targets.
//!
//! Works against AWS S3, Backblaze B2, MinIO, Wasabi and every other
//! S3-compatible store. Only what the offsite copy needs: put / multipart
//! upload (resumable: parts can be listed), ranged get, head, list, delete.
//! No SDK: one small dependency set, and the signing is unit-tested against
//! the published AWS test vector.

use hmac::{Hmac, Mac};
use horcrux_common::{Error, Result};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, Instant};

type HmacSha256 = Hmac<Sha256>;

/// Connection settings (credentials already decrypted).
#[derive(Clone)]
pub struct S3Conn {
    /// `https://s3.eu-central-003.backblazeb2.com`, `http://minio:9000`.
    /// Empty = AWS (`bucket.s3.<region>.amazonaws.com`).
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    /// `/bucket/key` URLs (MinIO, most others) instead of `bucket.host`.
    pub path_style: bool,
}

impl std::fmt::Debug for S3Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Conn")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("secret_key", &"<hidden>")
            .finish()
    }
}

/// Paces a transfer to a byte rate (shared by all parts of one copy).
#[derive(Clone)]
pub struct Throttle {
    inner: Option<Arc<ThrottleInner>>,
}

struct ThrottleInner {
    bytes_per_sec: u64,
    start: Instant,
    sent: std::sync::atomic::AtomicU64,
}

impl Throttle {
    pub fn unlimited() -> Self {
        Self { inner: None }
    }
    /// `0` = unlimited.
    pub fn new(bytes_per_sec: u64) -> Self {
        if bytes_per_sec == 0 {
            return Self::unlimited();
        }
        Self {
            inner: Some(Arc::new(ThrottleInner {
                bytes_per_sec,
                start: Instant::now(),
                sent: Default::default(),
            })),
        }
    }
    /// Wait until `n` more bytes may go out.
    pub async fn take(&self, n: usize) {
        let Some(t) = &self.inner else { return };
        let total = t
            .sent
            .fetch_add(n as u64, std::sync::atomic::Ordering::SeqCst)
            + n as u64;
        let due = Duration::from_secs_f64(total as f64 / t.bytes_per_sec as f64);
        let el = t.start.elapsed();
        if due > el {
            tokio::time::sleep(due - el).await;
        }
    }
}

/// One listed object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    pub key: String,
    pub size: u64,
    pub etag: String,
    /// Last modification, epoch seconds (0 = the listing gave none).
    pub modified: i64,
}

/// Object lock settings of a bucket.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LockInfo {
    pub enabled: bool,
    /// Default retention in days (0 = none set on the bucket).
    pub default_days: u32,
    pub mode: String,
}

/// Did the store refuse on purpose (no permission to delete, or the object
/// is locked), as opposed to a failure?
pub fn is_refusal(e: &Error) -> bool {
    let m = e.to_string();
    m.contains("HTTP 403")
        || m.contains("AccessDenied")
        || m.contains("ObjectLocked")
        || m.contains("object is WORM protected")
        || m.contains("Object Lock")
        || m.contains("retention")
}

/// Result of a list call (objects and common prefixes one level down).
#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub objects: Vec<ObjectInfo>,
    pub prefixes: Vec<String>,
}

pub struct S3Client {
    conn: S3Conn,
    http: reqwest::Client,
    /// Every object written gets a retention of this many days (object lock
    /// governance mode); 0 = none.
    lock_days: u32,
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// RFC 3986 encoding as SigV4 wants it (`/` kept when `keep_slash`).
pub(crate) fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b'/' if keep_slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// SigV4 signature for a request. `headers` must already include `host`
/// (lowercase names). Returns the `Authorization` header value.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sign(
    secret: &str,
    access: &str,
    region: &str,
    method: &str,
    path: &str,
    query: &[(String, String)],
    headers: &[(String, String)],
    payload_hash: &str,
    amz_date: &str,
) -> String {
    let date = &amz_date[..8];
    let mut q: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (uri_encode(k, false), uri_encode(v, false)))
        .collect();
    q.sort();
    let cq = q
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let mut h: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_lowercase(), v.trim().to_string()))
        .collect();
    h.sort();
    let ch: String = h.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed = h
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical = format!(
        "{method}\n{}\n{cq}\n{ch}\n{signed}\n{payload_hash}",
        uri_encode(path, true)
    );
    let scope = format!("{date}/{region}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical.as_bytes())
    );
    let k = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k = hmac(&k, region.as_bytes());
    let k = hmac(&k, b"s3");
    let k = hmac(&k, b"aws4_request");
    let sig = hex::encode(hmac(&k, to_sign.as_bytes()));
    format!("AWS4-HMAC-SHA256 Credential={access}/{scope}, SignedHeaders={signed}, Signature={sig}")
}

/// Text between `<tag>` and `</tag>` starting at `from`.
fn tag<'a>(xml: &'a str, name: &str, from: usize) -> Option<(&'a str, usize)> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let s = xml[from..].find(&open)? + from + open.len();
    let e = xml[s..].find(&close)? + s;
    Some((&xml[s..e], e + close.len()))
}

fn xml_unescape(s: &str) -> String {
    // numeric entities first (MinIO writes a quote as `&#34;`), `&amp;` last
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("&#") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 2..];
        let decoded = tail.find(';').and_then(|e| {
            let n = &tail[..e];
            let code = match n.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok(),
                None => n.parse().ok(),
            };
            code.and_then(char::from_u32).map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &tail[e + 1..];
            }
            None => {
                out.push_str("&#");
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl S3Client {
    /// Write every new object with a retention of `days` (needs a bucket with
    /// object lock).
    pub fn with_lock_days(mut self, days: u32) -> Self {
        self.lock_days = days;
        self
    }

    pub fn new(conn: S3Conn) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(3600))
            .build()
            .map_err(|e| Error::System(format!("http client: {e}")))?;
        Ok(Self {
            conn,
            http,
            lock_days: 0,
        })
    }

    fn host_and_path(&self, key: &str) -> Result<(String, String, String)> {
        // (scheme, host, path)
        let (scheme, host, base) = if self.conn.endpoint.is_empty() {
            let host = if self.conn.path_style {
                format!("s3.{}.amazonaws.com", self.conn.region)
            } else {
                format!("{}.s3.{}.amazonaws.com", self.conn.bucket, self.conn.region)
            };
            ("https".to_string(), host, String::new())
        } else {
            let ep = self.conn.endpoint.trim_end_matches('/');
            let (scheme, rest) = ep.split_once("://").ok_or_else(|| {
                Error::Validation("endpoint must start with http:// or https://".into())
            })?;
            let (host, base) = match rest.split_once('/') {
                Some((h, b)) => (h.to_string(), format!("/{b}")),
                None => (rest.to_string(), String::new()),
            };
            if !self.conn.path_style {
                // bucket.host virtual-hosted style
                (
                    scheme.to_string(),
                    format!("{}.{host}", self.conn.bucket),
                    base,
                )
            } else {
                (scheme.to_string(), host, base)
            }
        };
        let path = if self.conn.path_style {
            format!("{base}/{}/{key}", self.conn.bucket)
        } else {
            format!("{base}/{key}")
        };
        Ok((scheme, host, path))
    }

    /// Send one signed request, retrying transient failures (network, 5xx).
    async fn send(
        &self,
        method: &str,
        key: &str,
        query: &[(&str, String)],
        extra: &[(&str, String)],
        body: Vec<u8>,
        throttle: &Throttle,
    ) -> Result<(u16, Vec<(String, String)>, Vec<u8>)> {
        let mut extra: Vec<(&str, String)> = extra.to_vec();
        let creates = (method == "PUT" && query.is_empty() && !key.is_empty())
            || (method == "POST" && query.iter().any(|(k, _)| *k == "uploads"));
        if self.lock_days > 0 && creates {
            let until = chrono::Utc::now() + chrono::Duration::days(self.lock_days as i64);
            extra.push(("x-amz-object-lock-mode", "GOVERNANCE".into()));
            extra.push((
                "x-amz-object-lock-retain-until-date",
                until.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            ));
        }
        let extra = &extra[..];
        let mut last = String::new();
        for attempt in 0..4u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 * 3u64.pow(attempt - 1))).await;
            }
            match self
                .send_once(method, key, query, extra, &body, throttle)
                .await
            {
                Ok((st, h, b)) if st >= 500 => {
                    last = format!("HTTP {st}: {}", String::from_utf8_lossy(&b));
                    let _ = h;
                }
                Ok(r) => return Ok(r),
                Err(e) => last = e.to_string(),
            }
        }
        Err(Error::System(format!("S3 {method} {key}: {last}")))
    }

    async fn send_once(
        &self,
        method: &str,
        key: &str,
        query: &[(&str, String)],
        extra: &[(&str, String)],
        body: &[u8],
        throttle: &Throttle,
    ) -> Result<(u16, Vec<(String, String)>, Vec<u8>)> {
        let (scheme, host, path) = self.host_and_path(key)?;
        let amz_date = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let payload_hash = sha256_hex(body);
        let mut headers: Vec<(String, String)> = vec![
            ("host".into(), host.clone()),
            ("x-amz-content-sha256".into(), payload_hash.clone()),
            ("x-amz-date".into(), amz_date.clone()),
        ];
        for (k, v) in extra {
            headers.push((k.to_lowercase(), v.clone()));
        }
        let q: Vec<(String, String)> = query
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        let auth = sign(
            &self.conn.secret_key,
            &self.conn.access_key,
            &self.conn.region,
            method,
            &path,
            &q,
            &headers,
            &payload_hash,
            &amz_date,
        );
        let mut url = format!("{scheme}://{host}{}", uri_encode(&path, true));
        if !q.is_empty() {
            let mut qs: Vec<(String, String)> = q
                .iter()
                .map(|(k, v)| (uri_encode(k, false), uri_encode(v, false)))
                .collect();
            qs.sort();
            url.push('?');
            url.push_str(
                &qs.iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("&"),
            );
        }
        let m = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|e| Error::System(e.to_string()))?;
        let mut rb = self.http.request(m, &url);
        for (k, v) in &headers {
            if k != "host" {
                rb = rb.header(k.as_str(), v.as_str());
            }
        }
        rb = rb.header("authorization", auth);
        if !body.is_empty() || method == "PUT" || method == "POST" {
            // Stream the body in 64 KiB pieces so the limit is smooth.
            let t = throttle.clone();
            let data = body.to_vec();
            let total = data.len();
            let stream = futures::stream::unfold((data, 0usize, t), |(data, pos, t)| async move {
                if pos >= data.len() {
                    return None;
                }
                let end = (pos + 64 * 1024).min(data.len());
                t.take(end - pos).await;
                let chunk = data[pos..end].to_vec();
                Some((Ok::<_, std::io::Error>(chunk), (data, end, t)))
            });
            rb = rb
                .header("content-length", total.to_string())
                .body(reqwest::Body::wrap_stream(stream));
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| Error::System(format!("request failed: {e}")))?;
        let status = resp.status().as_u16();
        let hdrs = resp
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_lowercase(),
                    v.to_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| Error::System(format!("reading response: {e}")))?
            .to_vec();
        Ok((status, hdrs, bytes))
    }

    fn check(what: &str, st: u16, body: &[u8]) -> Result<()> {
        if (200..300).contains(&st) {
            return Ok(());
        }
        let text = String::from_utf8_lossy(body);
        let code = tag(&text, "Code", 0).map(|t| t.0).unwrap_or("");
        let msg = tag(&text, "Message", 0).map(|t| t.0).unwrap_or("");
        Err(Error::System(format!(
            "S3 {what}: HTTP {st} {code} {}",
            xml_unescape(msg)
        )))
    }

    fn etag(h: &[(String, String)]) -> String {
        h.iter()
            .find(|(k, _)| k == "etag")
            .map(|(_, v)| v.trim_matches('"').to_string())
            .unwrap_or_default()
    }

    /// Does the bucket exist and are the credentials accepted?
    pub async fn check_bucket(&self) -> Result<()> {
        let (st, _, b) = self
            .send(
                "GET",
                "",
                &[("list-type", "2".into()), ("max-keys", "1".into())],
                &[],
                vec![],
                &Throttle::unlimited(),
            )
            .await?;
        Self::check("bucket check", st, &b)
    }

    /// Object lock configuration of the bucket (`enabled` false = none).
    pub async fn object_lock(&self) -> Result<LockInfo> {
        let (st, _, b) = self
            .send(
                "GET",
                "",
                &[("object-lock", String::new())],
                &[],
                vec![],
                &Throttle::unlimited(),
            )
            .await?;
        let xml = String::from_utf8_lossy(&b).to_string();
        if st == 404 || xml.contains("ObjectLockConfigurationNotFound") {
            return Ok(LockInfo::default());
        }
        Self::check("object lock query", st, &b)?;
        let enabled = tag(&xml, "ObjectLockEnabled", 0)
            .map(|t| t.0 == "Enabled")
            .unwrap_or(false);
        let mode = tag(&xml, "Mode", 0)
            .map(|t| t.0.to_string())
            .unwrap_or_default();
        let days = tag(&xml, "Days", 0)
            .and_then(|t| t.0.parse::<u32>().ok())
            .or_else(|| {
                tag(&xml, "Years", 0)
                    .and_then(|t| t.0.parse::<u32>().ok())
                    .map(|y| y * 365)
            })
            .unwrap_or(0);
        Ok(LockInfo {
            enabled,
            default_days: days,
            mode,
        })
    }

    /// Create the bucket with object lock switched on (tests).
    pub async fn create_bucket_with_lock(&self) -> Result<()> {
        let (st, _, b) = self
            .send(
                "PUT",
                "",
                &[],
                &[("x-amz-bucket-object-lock-enabled", "true".into())],
                vec![],
                &Throttle::unlimited(),
            )
            .await?;
        if st == 409 && String::from_utf8_lossy(&b).contains("BucketAlreadyOwnedByYou") {
            return Ok(());
        }
        Self::check("create bucket", st, &b)
    }

    /// Create the bucket (tests and first setup; a no-op when it exists).
    pub async fn create_bucket(&self) -> Result<()> {
        let (st, _, b) = self
            .send("PUT", "", &[], &[], vec![], &Throttle::unlimited())
            .await?;
        if st == 409 && String::from_utf8_lossy(&b).contains("BucketAlreadyOwnedByYou") {
            return Ok(());
        }
        Self::check("create bucket", st, &b)
    }

    pub async fn put(&self, key: &str, data: Vec<u8>, throttle: &Throttle) -> Result<String> {
        let (st, h, b) = self.send("PUT", key, &[], &[], data, throttle).await?;
        Self::check(&format!("put {key}"), st, &b)?;
        Ok(Self::etag(&h))
    }

    /// `(size, etag)`; `None` when the object does not exist.
    pub async fn head(&self, key: &str) -> Result<Option<(u64, String)>> {
        let (st, h, b) = self
            .send("HEAD", key, &[], &[], vec![], &Throttle::unlimited())
            .await?;
        if st == 404 {
            return Ok(None);
        }
        Self::check(&format!("head {key}"), st, &b)?;
        let len = h
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.parse().ok())
            .unwrap_or(0);
        Ok(Some((len, Self::etag(&h))))
    }

    /// Whole object, or the byte range `start..=end`.
    /// The object-lock mode the store reports for an object ("GOVERNANCE",
    /// "COMPLIANCE"), None when it has no retention.
    pub async fn retention_mode(&self, key: &str) -> Result<Option<String>> {
        let (st, h, b) = self
            .send("HEAD", key, &[], &[], vec![], &Throttle::unlimited())
            .await?;
        Self::check(&format!("head {key}"), st, &b)?;
        Ok(h.iter()
            .find(|(k, _)| k == "x-amz-object-lock-mode")
            .map(|(_, v)| v.to_string())
            .filter(|v| !v.is_empty()))
    }

    pub async fn get(&self, key: &str, range: Option<(u64, u64)>) -> Result<Vec<u8>> {
        let extra: Vec<(&str, String)> = range
            .map(|(s, e)| vec![("range", format!("bytes={s}-{e}"))])
            .unwrap_or_default();
        let (st, _, b) = self
            .send("GET", key, &[], &extra, vec![], &Throttle::unlimited())
            .await?;
        Self::check(&format!("get {key}"), st, &b)?;
        Ok(b)
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        let (st, _, b) = self
            .send("DELETE", key, &[], &[], vec![], &Throttle::unlimited())
            .await?;
        if st == 404 {
            return Ok(());
        }
        Self::check(&format!("delete {key}"), st, &b)
    }

    /// List under `prefix`. `delimiter` groups keys into `prefixes`.
    pub async fn list(&self, prefix: &str, delimiter: Option<&str>) -> Result<Listing> {
        let mut out = Listing::default();
        let mut token: Option<String> = None;
        loop {
            let mut q = vec![
                ("list-type", "2".to_string()),
                ("prefix", prefix.to_string()),
            ];
            if let Some(d) = delimiter {
                q.push(("delimiter", d.to_string()));
            }
            if let Some(t) = &token {
                q.push(("continuation-token", t.clone()));
            }
            let (st, _, b) = self
                .send("GET", "", &q, &[], vec![], &Throttle::unlimited())
                .await?;
            Self::check("list", st, &b)?;
            let xml = String::from_utf8_lossy(&b).to_string();
            let mut pos = 0;
            while let Some((c, next)) = tag(&xml, "Contents", pos) {
                pos = next;
                let key = tag(c, "Key", 0)
                    .map(|t| xml_unescape(t.0))
                    .unwrap_or_default();
                let size = tag(c, "Size", 0)
                    .and_then(|t| t.0.parse().ok())
                    .unwrap_or(0);
                let etag = tag(c, "ETag", 0)
                    .map(|t| xml_unescape(t.0).trim_matches('"').to_string())
                    .unwrap_or_default();
                let modified = tag(c, "LastModified", 0)
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(t.0).ok())
                    .map(|d| d.timestamp())
                    .unwrap_or(0);
                out.objects.push(ObjectInfo {
                    key,
                    size,
                    etag,
                    modified,
                });
            }
            let mut pos = 0;
            while let Some((c, next)) = tag(&xml, "CommonPrefixes", pos) {
                pos = next;
                if let Some((p, _)) = tag(c, "Prefix", 0) {
                    out.prefixes.push(xml_unescape(p));
                }
            }
            let truncated = tag(&xml, "IsTruncated", 0)
                .map(|t| t.0 == "true")
                .unwrap_or(false);
            token = tag(&xml, "NextContinuationToken", 0).map(|t| xml_unescape(t.0));
            if !truncated || token.is_none() {
                break;
            }
        }
        Ok(out)
    }

    // ---- multipart (resumable) ----

    pub async fn create_multipart(&self, key: &str) -> Result<String> {
        let (st, _, b) = self
            .send(
                "POST",
                key,
                &[("uploads", String::new())],
                &[],
                vec![],
                &Throttle::unlimited(),
            )
            .await?;
        Self::check(&format!("start upload {key}"), st, &b)?;
        let xml = String::from_utf8_lossy(&b).to_string();
        tag(&xml, "UploadId", 0)
            .map(|t| xml_unescape(t.0))
            .ok_or_else(|| Error::System("S3: no UploadId in response".into()))
    }

    pub async fn upload_part(
        &self,
        key: &str,
        upload_id: &str,
        part: u32,
        data: Vec<u8>,
        throttle: &Throttle,
    ) -> Result<String> {
        let q = [
            ("partNumber", part.to_string()),
            ("uploadId", upload_id.to_string()),
        ];
        let (st, h, b) = self.send("PUT", key, &q, &[], data, throttle).await?;
        Self::check(&format!("upload part {part}"), st, &b)?;
        Ok(Self::etag(&h))
    }

    /// Parts the store already holds for an upload: `(number, etag, size)`.
    /// `None` when the upload no longer exists (expired or aborted).
    pub async fn list_parts(
        &self,
        key: &str,
        upload_id: &str,
    ) -> Result<Option<Vec<(u32, String, u64)>>> {
        let mut parts = Vec::new();
        let mut marker = 0u32;
        loop {
            let q = [
                ("uploadId", upload_id.to_string()),
                ("part-number-marker", marker.to_string()),
            ];
            let (st, _, b) = self
                .send("GET", key, &q, &[], vec![], &Throttle::unlimited())
                .await?;
            if st == 404 {
                return Ok(None);
            }
            Self::check("list parts", st, &b)?;
            let xml = String::from_utf8_lossy(&b).to_string();
            let mut pos = 0;
            while let Some((p, next)) = tag(&xml, "Part", pos) {
                pos = next;
                let n: u32 = tag(p, "PartNumber", 0)
                    .and_then(|t| t.0.parse().ok())
                    .unwrap_or(0);
                let e = tag(p, "ETag", 0)
                    .map(|t| xml_unescape(t.0).trim_matches('"').to_string())
                    .unwrap_or_default();
                let s: u64 = tag(p, "Size", 0)
                    .and_then(|t| t.0.parse().ok())
                    .unwrap_or(0);
                parts.push((n, e, s));
            }
            let truncated = tag(&xml, "IsTruncated", 0)
                .map(|t| t.0 == "true")
                .unwrap_or(false);
            match tag(&xml, "NextPartNumberMarker", 0).and_then(|t| t.0.parse().ok()) {
                Some(m) if truncated => marker = m,
                _ => break,
            }
        }
        Ok(Some(parts))
    }

    pub async fn complete_multipart(
        &self,
        key: &str,
        upload_id: &str,
        parts: &[(u32, String)],
    ) -> Result<()> {
        let mut xml = String::from("<CompleteMultipartUpload>");
        for (n, e) in parts {
            xml.push_str(&format!(
                "<Part><PartNumber>{n}</PartNumber><ETag>\"{}\"</ETag></Part>",
                xml_escape(e)
            ));
        }
        xml.push_str("</CompleteMultipartUpload>");
        let (st, _, b) = self
            .send(
                "POST",
                key,
                &[("uploadId", upload_id.to_string())],
                &[],
                xml.into_bytes(),
                &Throttle::unlimited(),
            )
            .await?;
        Self::check(&format!("complete upload {key}"), st, &b)?;
        // S3 can answer 200 with an <Error> body.
        if String::from_utf8_lossy(&b).contains("<Error>") {
            return Self::check("complete upload", 500, &b);
        }
        Ok(())
    }

    pub async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<()> {
        let (st, _, b) = self
            .send(
                "DELETE",
                key,
                &[("uploadId", upload_id.to_string())],
                &[],
                vec![],
                &Throttle::unlimited(),
            )
            .await?;
        if st == 404 {
            return Ok(());
        }
        Self::check("abort upload", st, &b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "GET Object" example of the AWS SigV4 documentation.
    #[test]
    fn sigv4_matches_aws_test_vector() {
        let headers = vec![
            (
                "host".to_string(),
                "examplebucket.s3.amazonaws.com".to_string(),
            ),
            ("range".to_string(), "bytes=0-9".to_string()),
            (
                "x-amz-content-sha256".to_string(),
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string(),
            ),
            ("x-amz-date".to_string(), "20130524T000000Z".to_string()),
        ];
        let auth = sign(
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "AKIAIOSFODNN7EXAMPLE",
            "us-east-1",
            "GET",
            "/test.txt",
            &[],
            &headers,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "20130524T000000Z",
        );
        assert!(
            auth.ends_with(
                "Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
            ),
            "{auth}"
        );
    }

    #[test]
    fn xml_tags() {
        let x = "<R><Contents><Key>a&amp;b</Key><Size>5</Size><ETag>&quot;abc&quot;</ETag></Contents></R>";
        let (c, _) = tag(x, "Contents", 0).unwrap();
        assert_eq!(xml_unescape(tag(c, "Key", 0).unwrap().0), "a&b");
    }

    #[test]
    fn numeric_entities_in_etags() {
        assert_eq!(xml_unescape("&#34;abc&#34;"), "\"abc\"");
        assert_eq!(xml_unescape("&#x22;d&#x22; &amp;lt;"), "\"d\" &lt;");
        assert_eq!(xml_unescape("a&#;b&#zz;"), "a&#;b&#zz;");
    }

    #[tokio::test]
    async fn throttle_paces() {
        let t = Throttle::new(100_000);
        let s = Instant::now();
        t.take(50_000).await;
        assert!(
            s.elapsed() >= Duration::from_millis(400),
            "{:?}",
            s.elapsed()
        );
    }
}

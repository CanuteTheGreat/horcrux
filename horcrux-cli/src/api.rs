//! API client for Horcrux server
use anyhow::Result;
use serde::de::DeserializeOwned;
use std::sync::Arc;
use tokio::sync::RwLock;

pub struct ApiClient {
    /// Where requests go (`http://localhost` for the socket: the host part is
    /// ignored, the scheme must not be https).
    base_url: String,
    /// What the user would type for this server: the address shown in links
    /// and compared by commands that only run on the local node. Over the
    /// socket that is the local HTTPS address.
    public_url: String,
    client: reqwest::Client,
    token: Arc<RwLock<Option<String>>>,
    /// Talking to the manager through the local admin socket (no HTTPS).
    via_socket: bool,
    /// What the running service says it is: asked at most once, and only when a request failed
    /// in a way an older service explains (see `check`).
    service: tokio::sync::OnceCell<Option<ServiceInfo>>,
}

/// What the running horcrux-api says about itself (`GET /api/version`, with fallbacks for older services).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServiceInfo {
    /// The build the process runs; `None` when the service predates the build record.
    pub build: Option<horcrux_common::buildinfo::BuildInfo>,
    /// When the process started, UTC epoch seconds, when it can say.
    pub started: Option<i64>,
    /// The installed package is newer than the code that runs.
    pub restart_needed: bool,
    /// The build the installed package carries.
    pub installed: Option<horcrux_common::buildinfo::BuildInfo>,
}

impl ServiceInfo {
    /// Read the answer of `GET /api/version` (an older service answers only `{"version": ..}`).
    pub fn from_version_answer(v: &serde_json::Value) -> Self {
        let build = |k: &str| serde_json::from_value(v[k].clone()).ok();
        ServiceInfo {
            build: build("running"),
            started: v["started"].as_i64(),
            restart_needed: v["restart_needed"].as_bool().unwrap_or(false),
            installed: build("installed_build"),
        }
    }
}

impl ApiClient {
    pub(crate) async fn execute(&self, req: reqwest::Request) -> Result<reqwest::Response> {
        Ok(self.client.execute(req).await?)
    }

    /// The server speaks HTTPS with a certificate from its own local CA by
    /// default. `ca_cert` (a PEM file, e.g. the node's
    /// `/etc/horcrux/ssl/ca.pem` or the download from `/api/tls/ca.pem`)
    /// makes that verify; `insecure` skips verification entirely.
    pub fn with_tls(
        base_url: &str,
        ca_cert: Option<&std::path::Path>,
        insecure: bool,
    ) -> Result<Self> {
        let mut b = reqwest::Client::builder();
        if let Some(path) = ca_cert {
            let pem = std::fs::read(path)
                .map_err(|e| anyhow::anyhow!("reading CA certificate {}: {}", path.display(), e))?;
            for cert in reqwest::Certificate::from_pem_bundle(&pem)? {
                b = b.add_root_certificate(cert);
            }
        }
        if insecure {
            b = b.danger_accept_invalid_certs(true);
        }
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            public_url: base_url.trim_end_matches('/').to_string(),
            client: b.build()?,
            token: Arc::new(RwLock::new(None)),
            via_socket: false,
            service: tokio::sync::OnceCell::new(),
        })
    }

    /// Talk to the manager on this host through its root-only local admin
    /// socket (`/run/horcrux-incus-admin.sock`): no TLS, no login, no token
    /// to expire. Only root can open it; the manager checks the peer uid.
    pub fn with_unix_socket(path: &std::path::Path) -> Result<Self> {
        Ok(Self {
            base_url: "http://localhost".to_string(),
            public_url: "https://localhost".to_string(),
            client: reqwest::Client::builder()
                .unix_socket(path)
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            token: Arc::new(RwLock::new(None)),
            via_socket: true,
            service: tokio::sync::OnceCell::new(),
        })
    }

    /// Is this client talking through the local admin socket?
    pub fn via_socket(&self) -> bool {
        self.via_socket
    }

    /// The address of the API server as a person types it (see `public_url`)
    pub fn public_url(&self) -> &str {
        &self.public_url
    }

    /// Set the authentication token
    pub async fn set_token(&self, token: String) {
        let mut t = self.token.write().await;
        *t = Some(token);
    }

    /// Get the current token
    pub async fn get_token(&self) -> Option<String> {
        let t = self.token.read().await;
        t.clone()
    }

    /// Clear the authentication token
    pub async fn clear_token(&self) {
        let mut t = self.token.write().await;
        *t = None;
    }

    /// Build request with authentication header
    pub(crate) async fn build_request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> reqwest::RequestBuilder {
        let url = format!("{}{}", self.base_url, path);
        let mut request = self.client.request(method, &url);

        // Add authentication header if token exists
        if let Some(token) = self.get_token().await {
            request = request.header("Authorization", format!("Bearer {}", token));
        }

        request
    }

    async fn get_json_quiet(&self, path: &str) -> Option<serde_json::Value> {
        let r = self
            .build_request(reqwest::Method::GET, path)
            .await
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
            .ok()?;
        if !r.status().is_success() {
            return None;
        }
        r.json().await.ok()
    }

    /// What the running service is (asked once per run and kept). One cheap public call; only a service that does
    /// not report its build costs two more (`/api/system/version`, `/api/health/detailed` for its uptime).
    /// `None`: the service did not answer at all.
    pub async fn service_info(&self) -> Option<&ServiceInfo> {
        self.service
            .get_or_init(|| async {
                let v = self.get_json_quiet("/api/version").await?;
                let mut info = ServiceInfo::from_version_answer(&v);
                if info.build.is_none() {
                    if let Some(s) = self.get_json_quiet("/api/system/version").await {
                        info.build = serde_json::from_value(s["running"].clone()).ok();
                    }
                }
                if info.started.is_none() {
                    if let Some(h) = self.get_json_quiet("/api/health/detailed").await {
                        let now = chrono::Utc::now().timestamp();
                        info.started = h["uptime_seconds"].as_i64().map(|u| now - u);
                        if info.build.is_none() {
                            info.build = serde_json::from_value(h["build"].clone()).ok();
                        }
                    }
                }
                Some(info)
            })
            .await
            .as_ref()
    }

    /// Turn a non-2xx answer into an error a person can act on. A 404 for a
    /// route this version does not have says so (and what to do), a 404 for
    /// an object names the object (the server's own message), anything else
    /// keeps the status and the server's text.
    async fn check(
        &self,
        method: reqwest::Method,
        path: &str,
        response: reqwest::Response,
    ) -> Result<reqwest::Response> {
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if route_is_missing(status.as_u16(), &text) {
            // a request this CLI knows that the service does not: ask the service what it is, once
            let svc = self.service_info().await;
            if let Some(m) = describe_older_service(
                method.as_str(),
                path,
                svc,
                &horcrux_common::buildinfo::current(),
                chrono::Utc::now().timestamp(),
            ) {
                anyhow::bail!(m);
            }
        }
        anyhow::bail!(describe_failure(
            status.as_u16(),
            &text,
            method.as_str(),
            path,
            self.via_socket
        ))
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let response = self
            .build_request(reqwest::Method::GET, path)
            .await
            .send()
            .await?;
        let response = self.check(reqwest::Method::GET, path, response).await?;

        let data = response.json().await?;
        Ok(data)
    }

    /// GET a body that is not JSON (a file the server renders).
    pub async fn get_bytes(&self, path: &str) -> Result<Vec<u8>> {
        let response = self
            .build_request(reqwest::Method::GET, path)
            .await
            .send()
            .await?;
        let response = self.check(reqwest::Method::GET, path, response).await?;
        Ok(response.bytes().await?.to_vec())
    }

    pub async fn post<T: DeserializeOwned, B: serde::Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let response = self
            .build_request(reqwest::Method::POST, path)
            .await
            .json(body)
            .send()
            .await?;
        let response = self.check(reqwest::Method::POST, path, response).await?;

        let data = response.json().await?;
        Ok(data)
    }

    pub async fn post_empty<B: serde::Serialize>(&self, path: &str, body: &B) -> Result<()> {
        let response = self
            .build_request(reqwest::Method::POST, path)
            .await
            .json(body)
            .send()
            .await?;
        self.check(reqwest::Method::POST, path, response).await?;

        Ok(())
    }

    pub async fn put<T: DeserializeOwned, B: serde::Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        let response = self
            .build_request(reqwest::Method::PUT, path)
            .await
            .json(body)
            .send()
            .await?;
        let response = self.check(reqwest::Method::PUT, path, response).await?;

        let data = response.json().await?;
        Ok(data)
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        let response = self
            .build_request(reqwest::Method::DELETE, path)
            .await
            .send()
            .await?;
        self.check(reqwest::Method::DELETE, path, response).await?;

        Ok(())
    }

    pub async fn patch_empty<B: serde::Serialize>(&self, path: &str, body: &B) -> Result<()> {
        let response = self
            .build_request(reqwest::Method::PATCH, path)
            .await
            .json(body)
            .send()
            .await?;
        self.check(reqwest::Method::PATCH, path, response).await?;

        Ok(())
    }
}

/// Is this answer "there is no such route" (as opposed to "there is no such VM")? A 405 is the same
/// problem: an older service has the path but not the method.
pub fn route_is_missing(status: u16, body: &str) -> bool {
    if status == 405 {
        return true;
    }
    if status != 404 {
        return false;
    }
    let json: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let code = json
        .as_ref()
        .and_then(|j| j["error"].as_str())
        .unwrap_or("");
    let message = json
        .as_ref()
        .and_then(|j| j["message"].as_str())
        .unwrap_or("");
    code == "ROUTE_NOT_FOUND" || message.is_empty()
}

/// The restart command for the running service, in words.
pub const RESTART_SERVICE: &str =
    "restart it with `rc-service horcrux-api restart` (OpenRC) or `systemctl restart horcrux-api` (systemd); \
     running guests keep running";

/// An older command that still works on an old service for a request that does not exist there, if there is one.
pub fn older_command(method: &str, path: &str) -> Option<String> {
    let shown = path.split('?').next().unwrap_or(path);
    let parts: Vec<&str> = shown.trim_matches('/').split('/').collect();
    match (method, parts.as_slice()) {
        ("POST", ["api", "vms", id, "shutdown"]) => Some(format!(
            "`horcrux vm stop {id}` works with the old service: it powers the VM off at once \
             instead of asking the guest to shut down first"
        )),
        ("POST", ["api", "vms", id, "reboot"]) => Some(format!(
            "`horcrux vm stop {id}` and then `horcrux vm start {id}` work with the old service \
             (the stop is immediate, the guest is not asked first)"
        )),
        ("PUT", ["api", "vms", id, "config"]) => Some(format!(
            "stop the VM with `horcrux vm stop {id}`, change it, and start it again; a running VM's \
             settings cannot be saved by the old service"
        )),
        _ => None,
    }
}

/// The message for a request the service does not know, when the service can be compared with this CLI.
/// `None` when the service could not be asked (the generic message in `describe_failure` is used then).
pub fn describe_older_service(
    method: &str,
    path: &str,
    svc: Option<&ServiceInfo>,
    cli: &horcrux_common::buildinfo::BuildInfo,
    now: i64,
) -> Option<String> {
    use horcrux_common::buildinfo::{compare, format_ago, format_utc_minutes, Age};
    let svc = svc?;
    let shown = path.split('?').next().unwrap_or(path);
    let age = compare(cli, svc.build.as_ref());
    let what = match &svc.build {
        Some(b) => b.one_line(),
        None => "an older build that does not report its version".to_string(),
    };
    let since = svc
        .started
        .map(|e| {
            format!(
                ", running since {} ({} ago)",
                format_utc_minutes(e),
                format_ago(e, now)
            )
        })
        .unwrap_or_default();
    let mut out = match age {
        Age::Older => format!(
            "the running horcrux-api is older than this horcrux command and does not offer {method} {shown}.\n  \
             service: {what}{since}\n  this command: {}\n  fix: {RESTART_SERVICE}.",
            cli.one_line()
        ),
        Age::Newer => format!(
            "the running horcrux-api ({what}{since}) is newer than this horcrux command ({}) and does not offer \
             {method} {shown}. Update the horcrux package on this machine.",
            cli.one_line()
        ),
        Age::Same => {
            return Some(format!(
                "this Horcrux version does not offer {method} {shown}: the running horcrux-api is the same build \
                 as this command ({what}{since}), so this feature is not built into it. Restarting does not help."
            ))
        }
        Age::Unknown => return None, // cannot compare: the generic message in `describe_failure` applies
    };
    if age == Age::Older && svc.restart_needed {
        out.push_str("\n  The installed package is newer than what runs, so the restart brings the new version.");
    }
    if age == Age::Older {
        if let Some(c) = older_command(method, path) {
            out.push_str(&format!("\n  until then: {c}."));
        }
    }
    Some(out)
}

/// `horcrux versions`: what the running service is, set against the installed package and this command.
pub fn service_status_lines(
    svc: &ServiceInfo,
    cli: &horcrux_common::buildinfo::BuildInfo,
    now: i64,
) -> Vec<String> {
    use horcrux_common::buildinfo::{compare, format_ago, format_utc_minutes, Age};
    let what = svc
        .build
        .as_ref()
        .map(|b| b.one_line())
        .unwrap_or_else(|| "an older build that does not report its version".into());
    let since = svc
        .started
        .map(|e| {
            format!(
                ", running since {} ({} ago)",
                format_utc_minutes(e),
                format_ago(e, now)
            )
        })
        .unwrap_or_default();
    let mut out = vec![format!("running service: {what}{since}")];
    if svc.restart_needed || (svc.build.is_none() && svc.installed.is_none()) {
        let pkg = svc
            .installed
            .as_ref()
            .map(|i| format!(" ({})", i.one_line()))
            .unwrap_or_default();
        out.push(format!(
            "WARNING: the running service is older than the installed package{pkg}: {RESTART_SERVICE}."
        ));
    } else {
        match compare(cli, svc.build.as_ref()) {
            Age::Older => out.push(format!(
                "WARNING: the running service is older than this horcrux command ({}): {RESTART_SERVICE}.",
                cli.one_line()
            )),
            Age::Newer => out.push(
                "the running service is newer than this horcrux command: update the horcrux package here"
                    .into(),
            ),
            Age::Same | Age::Unknown => out.push("the running service is the installed version".into()),
        }
    }
    out
}

/// The message for a failed request (see `ApiClient::check`).
pub fn describe_failure(
    status: u16,
    body: &str,
    method: &str,
    path: &str,
    via_socket: bool,
) -> String {
    let json: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let code = json
        .as_ref()
        .and_then(|j| j["error"].as_str())
        .unwrap_or("");
    let message = json
        .as_ref()
        .and_then(|j| j["message"].as_str())
        .unwrap_or("");
    let shown = path.split('?').next().unwrap_or(path);
    if status == 404 && code == "ROUTE_NOT_FOUND" {
        let hint = if via_socket {
            " (asked through the local admin socket; the running horcrux-api may be older \
             than this CLI: restart it, or use HTTPS with --server and `horcrux auth login`)"
        } else {
            " (the server is older than this CLI, or was built without that feature)"
        };
        return format!("{message}{hint}");
    }
    if status == 404 && message.is_empty() {
        // Servers before the JSON route-not-found answer: a bare 404 can only
        // be a missing route (an unknown VM or container always has a message).
        let hint = if via_socket {
            "the local admin socket of the running horcrux-api is older than this CLI \
             and does not serve it: restart horcrux-api, or use HTTPS with --server and \
             `horcrux auth login`"
        } else {
            "the server is older than this CLI, or was built without that feature"
        };
        return format!("this Horcrux version does not offer {method} {shown} ({hint})");
    }
    if status == 404 {
        return format!("not found: {message}");
    }
    // the server puts a 424's hint in `details`
    let hint = json
        .as_ref()
        .and_then(|j| j["hint"].as_str().or_else(|| j["details"].as_str()))
        .unwrap_or("");
    if message.is_empty() {
        format!("API request failed: {status} - {body}")
    } else if hint.is_empty() {
        format!("API request failed: {status} - {message}")
    } else {
        format!("API request failed: {status} - {message} ({hint})")
    }
}

/// The root-only local admin socket of the manager on this host.
pub const LOCAL_ADMIN_SOCKET: &str = "/run/horcrux-incus-admin.sock";

/// Is this process running as root (effective uid 0)?
pub fn running_as_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|t| {
            t.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(2).map(|u| u == "0"))
        })
        .unwrap_or(false)
}

/// Should the CLI use the local admin socket instead of HTTPS + login?
/// Yes for root on the manager's host when no server, key or token was
/// given explicitly and the command is one the socket serves.
pub fn prefer_local_socket(
    explicit_server: bool,
    explicit_key: bool,
    root: bool,
    socket_present: bool,
    served: bool,
    opted_out: bool,
) -> bool {
    root && socket_present && served && !explicit_server && !explicit_key && !opted_out
}

#[cfg(test)]
mod local_socket_tests {
    use super::*;

    #[test]
    fn the_socket_client_answers_to_the_local_https_address() {
        // `datastore` runs only against https://localhost, `sandbox` prints links
        // from it: the socket's http://localhost must not leak into either
        let c = ApiClient::with_unix_socket(std::path::Path::new("/nonexistent.sock")).unwrap();
        assert_eq!(c.public_url(), "https://localhost");
        assert!(c.via_socket());
    }

    #[test]
    fn unknown_route_404_says_so() {
        let body = r#"{"status":404,"error":"ROUTE_NOT_FOUND","message":"this Horcrux version (0.2.0) does not offer POST /api/x"}"#;
        let m = describe_failure(404, body, "POST", "/api/x", true);
        assert!(m.starts_with("this Horcrux version (0.2.0) does not offer POST /api/x"));
        assert!(m.contains("restart"));
        let m = describe_failure(404, "", "POST", "/api/vms/a/shutdown?x=1", true);
        assert!(m.contains("does not offer POST /api/vms/a/shutdown"));
        assert!(!m.contains("x=1"));
    }

    #[test]
    fn unknown_vm_404_names_the_vm() {
        let body =
            r#"{"status":404,"error":"NOT_FOUND","message":"Virtual machine 'nope' not found"}"#;
        let m = describe_failure(404, body, "POST", "/api/vms/nope/shutdown", true);
        assert_eq!(m, "not found: Virtual machine 'nope' not found");
    }

    use horcrux_common::buildinfo::BuildInfo;

    fn build(commit: &str, epoch: &str) -> BuildInfo {
        BuildInfo::new("0.2.0", commit, epoch, "daily")
    }
    const CLI_COMMIT: &str = "9f8e7d6c5b4a39281706f5e4d3c2b1a098765432";
    const OLD_COMMIT: &str = "1a2b3c4d5e6f708192a3b4c5d6e7f80910111213";
    // 2026-12-31 and 2026-12-26 (UTC)
    const NEW_EPOCH: &str = "1798700000";
    const OLD_EPOCH: &str = "1798270000";

    fn old_service() -> ServiceInfo {
        ServiceInfo {
            build: Some(build(OLD_COMMIT, OLD_EPOCH)),
            started: Some(1_798_280_000),
            restart_needed: true,
            installed: Some(build(CLI_COMMIT, NEW_EPOCH)),
        }
    }

    #[test]
    fn old_service_says_older_version_since_when_restart_and_the_old_command() {
        let cli = build(CLI_COMMIT, NEW_EPOCH);
        let m = describe_older_service(
            "POST",
            "/api/vms/117/shutdown",
            Some(&old_service()),
            &cli,
            1_798_700_000,
        )
        .unwrap();
        assert!(m.contains("older than this horcrux command"), "{m}");
        assert!(m.contains("POST /api/vms/117/shutdown"), "{m}");
        assert!(m.contains(&OLD_COMMIT[..9]), "service version: {m}");
        assert!(m.contains("running since 2026-12-26"), "{m}");
        assert!(m.contains("rc-service horcrux-api restart"), "{m}");
        assert!(m.contains("systemctl restart horcrux-api"), "{m}");
        assert!(m.contains("guests keep running"), "{m}");
        assert!(m.contains("`horcrux vm stop 117` works"), "{m}");
        assert!(m.contains("installed package is newer"), "{m}");
        assert!(!m.contains("404"), "{m}");
    }

    #[test]
    fn old_service_without_an_older_command_does_not_invent_one() {
        let cli = build(CLI_COMMIT, NEW_EPOCH);
        let m = describe_older_service(
            "GET",
            "/api/x/new",
            Some(&old_service()),
            &cli,
            1_798_700_000,
        )
        .unwrap();
        assert!(m.contains("restart"), "{m}");
        assert!(!m.contains("until then"), "{m}");
    }

    #[test]
    fn a_service_that_reports_no_build_is_still_called_older() {
        let cli = build(CLI_COMMIT, NEW_EPOCH);
        let svc = ServiceInfo::from_version_answer(
            &serde_json::json!({"version": "0.1.0_p202612220658"}),
        );
        assert_eq!(svc.build, None);
        let m = describe_older_service("POST", "/api/vms/5/reboot", Some(&svc), &cli, 0).unwrap();
        assert!(m.contains("does not report its version"), "{m}");
        assert!(
            m.contains("`horcrux vm stop 5` and then `horcrux vm start 5`"),
            "{m}"
        );
    }

    #[test]
    fn equal_versions_say_the_feature_is_not_built_in() {
        // same build on both sides: the service is not older, and a restart would not help
        let cli = build(CLI_COMMIT, NEW_EPOCH);
        let same = ServiceInfo {
            build: Some(cli.clone()),
            ..Default::default()
        };
        let m =
            describe_older_service("POST", "/api/vms/1/shutdown", Some(&same), &cli, 0).unwrap();
        assert!(m.contains("same build as this command"), "{m}");
        assert!(!m.contains("older"), "{m}");
        assert!(!m.contains("rc-service"), "{m}");
        // service unreachable: also nothing (the generic message applies)
        assert_eq!(
            describe_older_service("POST", "/api/x", None, &cli, 0),
            None
        );
    }

    #[test]
    fn a_newer_service_says_to_update_the_package() {
        let cli = build(OLD_COMMIT, OLD_EPOCH);
        let svc = ServiceInfo {
            build: Some(build(CLI_COMMIT, NEW_EPOCH)),
            ..Default::default()
        };
        let m = describe_older_service("POST", "/api/x", Some(&svc), &cli, 0).unwrap();
        assert!(m.contains("newer than this horcrux command"), "{m}");
        assert!(m.contains("Update the horcrux package"), "{m}");
    }

    #[test]
    fn which_answers_mean_a_missing_route() {
        assert!(route_is_missing(405, ""));
        assert!(route_is_missing(404, ""));
        assert!(route_is_missing(
            404,
            r#"{"error":"ROUTE_NOT_FOUND","message":"x"}"#
        ));
        assert!(!route_is_missing(
            404,
            r#"{"error":"NOT_FOUND","message":"Virtual machine 'a' not found"}"#
        ));
        assert!(!route_is_missing(409, ""));
    }

    #[test]
    fn the_version_answer_of_a_current_service_is_read() {
        let b = build(CLI_COMMIT, NEW_EPOCH);
        let v = serde_json::json!({"version": "p", "running": b, "started": 5, "restart_needed": true, "installed_build": b});
        let i = ServiceInfo::from_version_answer(&v);
        assert_eq!(i.build, Some(b.clone()));
        assert_eq!(i.started, Some(5));
        assert!(i.restart_needed);
        assert_eq!(i.installed, Some(b));
    }

    #[test]
    fn the_versions_command_flags_a_service_older_than_the_package() {
        let cli = build(CLI_COMMIT, NEW_EPOCH);
        let l = service_status_lines(&old_service(), &cli, 1_798_700_000);
        assert!(l[0].starts_with("running service: "), "{l:?}");
        assert!(l[0].contains("running since 2026-12-26"), "{l:?}");
        assert!(
            l[1].starts_with("WARNING: the running service is older than the installed package"),
            "{l:?}"
        );
        let ok = ServiceInfo {
            build: Some(cli.clone()),
            started: Some(1_798_699_000),
            ..Default::default()
        };
        let l = service_status_lines(&ok, &cli, 1_798_700_000);
        assert_eq!(l[1], "the running service is the installed version");
    }

    /// A one-thread HTTP server: `/api/version` answers `version_answer`, everything else 404 with an empty body (an old
    /// service that has none of the new routes). Returns the address and the requests seen, in order.
    async fn fake_service(
        version_answer: serde_json::Value,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = req.lines().next().unwrap_or("").to_string();
                let mut it = line.split_whitespace();
                let (method, path) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
                log.lock().unwrap().push(format!("{method} {path}"));
                let (status, body) = if path == "/api/version" {
                    ("200 OK", version_answer.to_string())
                } else {
                    ("404 Not Found", String::new())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        (addr, seen)
    }

    #[tokio::test]
    async fn the_client_explains_an_old_service_once_and_keeps_the_answer() {
        // an old service: answers /api/version with the package version only, knows no /shutdown
        let (addr, seen) =
            fake_service(serde_json::json!({"version": "0.1.0_p202612220658"})).await;
        let c = ApiClient::with_tls(&addr, None, false).unwrap();
        let e = c
            .post_empty("/api/vms/117/shutdown", &serde_json::json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("older than this horcrux command"), "{e}");
        assert!(e.contains("`horcrux vm stop 117` works"), "{e}");
        assert!(e.contains("rc-service horcrux-api restart"), "{e}");
        // a second failure reuses the answer: /api/version was asked once
        let _ = c
            .post_empty("/api/vms/117/reboot", &serde_json::json!({}))
            .await;
        let asked = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|l| *l == "GET /api/version")
            .count();
        assert_eq!(asked, 1, "{:?}", seen.lock().unwrap());
    }

    #[tokio::test]
    async fn the_client_with_equal_versions_does_not_blame_the_service() {
        let cli = horcrux_common::buildinfo::current();
        let (addr, _) =
            fake_service(serde_json::json!({"version": "p", "running": cli, "started": 5})).await;
        let c = ApiClient::with_tls(&addr, None, false).unwrap();
        let e = c
            .post_empty("/api/vms/117/shutdown", &serde_json::json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert!(!e.contains("older than"), "{e}");
        assert!(
            e.contains("does not offer POST /api/vms/117/shutdown"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn a_missing_object_is_not_blamed_on_the_service_version() {
        // 404 with the server's own message names the VM and never asks the service for its version
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut b = vec![0u8; 4096];
            let _ = s.read(&mut b).await;
            let body = r#"{"error":"NOT_FOUND","message":"Virtual machine 'nope' not found"}"#;
            let _ = s
                .write_all(format!("HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
                .await;
        });
        let c = ApiClient::with_tls(&addr, None, false).unwrap();
        let e = c
            .post_empty("/api/vms/nope/shutdown", &serde_json::json!({}))
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(e, "not found: Virtual machine 'nope' not found");
    }

    #[test]
    fn root_on_the_host_uses_the_socket_unless_told_otherwise() {
        assert!(prefer_local_socket(false, false, true, true, true, false));
        assert!(!prefer_local_socket(true, false, true, true, true, false)); // --server
        assert!(!prefer_local_socket(false, true, true, true, true, false)); // --api-key
        assert!(!prefer_local_socket(false, false, false, true, true, false)); // not root
        assert!(!prefer_local_socket(false, false, true, false, true, false)); // no socket
        assert!(!prefer_local_socket(false, false, true, true, false, false)); // not served
        assert!(!prefer_local_socket(false, false, true, true, true, true)); // opted out
    }
}

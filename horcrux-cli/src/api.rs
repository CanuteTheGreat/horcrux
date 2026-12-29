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

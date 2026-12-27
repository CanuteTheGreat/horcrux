//! API client for Horcrux server
use anyhow::Result;
use serde::de::DeserializeOwned;
use std::sync::Arc;
use tokio::sync::RwLock;

pub struct ApiClient {
    base_url: String,
    client: reqwest::Client,
    token: Arc<RwLock<Option<String>>>,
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
            client: b.build()?,
            token: Arc::new(RwLock::new(None)),
        })
    }

    /// Talk to the manager on this host through its root-only local admin
    /// socket (`/run/horcrux-incus-admin.sock`): no TLS, no login, no token
    /// to expire. Only root can open it; the manager checks the peer uid.
    pub fn with_unix_socket(path: &std::path::Path) -> Result<Self> {
        Ok(Self {
            base_url: "http://localhost".to_string(),
            client: reqwest::Client::builder()
                .unix_socket(path)
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            token: Arc::new(RwLock::new(None)),
        })
    }

    /// The configured base URL for the API server
    pub fn base_url(&self) -> &str {
        &self.base_url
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

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let response = self
            .build_request(reqwest::Method::GET, path)
            .await
            .send()
            .await?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            anyhow::bail!("API request failed: {} - {}", status, error_text);
        }

        let data = response.json().await?;
        Ok(data)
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

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            anyhow::bail!("API request failed: {} - {}", status, error_text);
        }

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

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            anyhow::bail!("API request failed: {} - {}", status, error_text);
        }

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

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            anyhow::bail!("API request failed: {} - {}", status, error_text);
        }

        let data = response.json().await?;
        Ok(data)
    }

    pub async fn delete(&self, path: &str) -> Result<()> {
        let response = self
            .build_request(reqwest::Method::DELETE, path)
            .await
            .send()
            .await?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            anyhow::bail!("API request failed: {} - {}", status, error_text);
        }

        Ok(())
    }

    pub async fn patch_empty<B: serde::Serialize>(&self, path: &str, body: &B) -> Result<()> {
        let response = self
            .build_request(reqwest::Method::PATCH, path)
            .await
            .json(body)
            .send()
            .await?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            anyhow::bail!("API request failed: {} - {}", status, error_text);
        }

        Ok(())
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

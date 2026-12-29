//! registry-order: 20
//! Discover documented routes and call any JSON endpoint with normal CLI credentials.
use crate::api::ApiClient;
use crate::output::{print_single, OutputFormat};
use anyhow::{ensure, Context, Result};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{json, Value};

// This area's top-level `horcrux` commands (registered by build.rs, see commands/mod.rs).
#[derive(clap::Subcommand)]
pub enum Cmd {
    /// Explore the server schema and call JSON API endpoints
    Api {
        #[command(subcommand)]
        command: crate::commands::shell::Shell,
    },
}

impl crate::commands::Area for Cmd {
    async fn run(self, ctx: &mut crate::commands::Ctx<'_>) -> anyhow::Result<()> {
        match self {
            Cmd::Api { command } => run(command, ctx.api, ctx.output).await,
        }
    }
}


#[derive(Subcommand)]
pub enum Shell {
    /// List documented API paths under a prefix
    Ls {
        #[arg(default_value = "/api")]
        path: String,
    },
    /// Show methods, parameters and responses for a documented path
    Usage { path: String },
    /// GET a path, including any URL-encoded query string
    Get { path: String },
    /// POST a JSON document
    Create(Write),
    /// PUT a JSON document
    Set(Write),
    /// DELETE a resource
    Delete { path: String },
}

#[derive(clap::Args)]
pub struct Write {
    path: String,
    /// JSON body, or - to read from stdin
    #[arg(long, default_value = "{}")]
    data: String,
}

fn body(data: &str) -> Result<Value> {
    Ok(if data == "-" {
        serde_json::from_reader(std::io::stdin().lock())?
    } else {
        serde_json::from_str(data)?
    })
}

fn describe(schema: &Value, path: &str, list: bool) -> Result<Value> {
    let paths = schema["paths"]
        .as_object()
        .context("missing OpenAPI paths")?;
    let path = path.trim_end_matches('/');
    if list {
        let prefix = format!("{path}/");
        return Ok(json!(paths
            .keys()
            .filter(|k| *k == path || k.starts_with(&prefix))
            .collect::<Vec<_>>()));
    }
    let methods = paths.get(path).or_else(|| {
        paths
            .iter()
            .find(|(pattern, _)| {
                let parts = pattern.split('/');
                parts.clone().count() == path.split('/').count()
                    && parts.zip(path.split('/')).all(|(a, b)| {
                        a == b || (a.starts_with('{') && a.ends_with('}') && !b.is_empty())
                    })
            })
            .map(|(_, v)| v)
    });
    Ok(methods
        .context("undocumented path (use api ls to list documented paths)")?
        .clone())
}

pub async fn run(command: Shell, api: &ApiClient, output: &str) -> Result<()> {
    let list = matches!(command, Shell::Ls { .. });
    let format = OutputFormat::from_str(output);
    let (method, path, data) = match command {
        Shell::Ls { path } | Shell::Usage { path } => {
            let spec = api
                .build_request(Method::GET, "/api/openapi.yaml")
                .await
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?;
            return print_single(
                &describe(&serde_yaml::from_slice(&spec)?, &path, list)?,
                format,
            );
        }
        Shell::Get { path } => (Method::GET, path, None),
        Shell::Delete { path } => (Method::DELETE, path, None),
        Shell::Create(w) => (Method::POST, w.path, Some(body(&w.data)?)),
        Shell::Set(w) => (Method::PUT, w.path, Some(body(&w.data)?)),
    };
    let method_name = method.to_string();
    let mut req = api.build_request(method, &path).await;
    if let Some(v) = data {
        req = req.json(&v);
    }
    let req = req.build()?;
    ensure!(
        path.starts_with("/api/")
            && req.url().path().starts_with("/api/")
            && req.url().fragment().is_none(),
        "expected an /api/ path"
    );
    let response = api.execute(req).await?;
    let status = response.status();
    let bytes = response.bytes().await?;
    ensure!(
        status.is_success(),
        "{}",
        crate::api::describe_failure(
            status.as_u16(),
            &String::from_utf8_lossy(&bytes),
            &method_name,
            &path,
            api.via_socket(),
        )
    );
    if !bytes.is_empty() {
        let value = serde_json::from_slice::<Value>(&bytes)
            .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes)));
        print_single(&value, format)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn schema_respects_segments_and_literal_routes() {
        let s = json!({"paths":{"/api/vms/{id}":{"get":{}}, "/api/vms/all":{"post":{}}, "/api/vms2":{}}});
        assert_eq!(
            describe(&s, "/api/vms/", true)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            describe(&s, "/api/vms/42", false).unwrap(),
            json!({"get":{}})
        );
        assert_eq!(
            describe(&s, "/api/vms/all", false).unwrap(),
            json!({"post":{}})
        );
        assert!(describe(&s, "/api/vms/42/start", false).is_err());
        assert!(body("{").is_err());
    }
}

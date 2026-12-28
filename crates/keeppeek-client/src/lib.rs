//! HTTP health client and CLI arguments for the KeepPeek server.

use clap::Parser;
use serde::{Deserialize, Serialize};
use ureq::Agent;

/// Health status reported by the KeepPeek server.
#[derive(Debug, Deserialize, Serialize)]
pub struct Health {
    pub status: String,
}

/// Command-line arguments for the `keeppeek-client` binary.
#[derive(Parser, Debug)]
pub struct ClientCli {
    /// Server base URL
    #[arg(short, long, default_value = "http://localhost:8081")]
    pub server: String,
}

/// Synchronous HTTP client for KeepPeek health probes.
pub struct KeepPeekClient {
    http: Agent,
    base_url: String,
}

impl KeepPeekClient {
    /// Creates a client targeting `base_url`.
    pub fn new(base_url: &str) -> Self {
        Self {
            http: Agent::config_builder()
                .tls_config(
                    ureq::tls::TlsConfig::builder()
                        .provider(ureq::tls::TlsProvider::NativeTls)
                        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                        .build(),
                )
                .build()
                .into(),
            base_url: base_url.trim_end_matches('/').to_owned(),
        }
    }

    /// Queries `/metrics` and returns health status on HTTP 2xx.
    ///
    /// # Errors
    /// Returns an error if the HTTP request fails or the server returns a non-success status.
    pub fn health(&self) -> anyhow::Result<Health> {
        let response = self
            .http
            .get(&format!("{}/metrics", self.base_url))
            .call()?;
        if !response.status().is_success() {
            anyhow::bail!("GET /metrics returned HTTP {}", response.status());
        }
        Ok(Health {
            status: "ok".to_owned(),
        })
    }
}

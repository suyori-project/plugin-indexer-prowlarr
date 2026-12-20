use std::time::Duration;
use suyori_plugin_sdk::{SdkError, SecretString, read_secret_file};
use thiserror::Error;
use url::Url;

/// Default upstream HTTP timeout in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 15_000;

/// Default maximum downloadable payload size (16 MiB).
pub const DEFAULT_MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

/// Configuration errors produced while loading [`ProwlarrConfig`].
#[derive(Debug, Error)]
pub enum ProwlarrConfigError {
    /// Required environment variable is missing or blank.
    #[error("missing required environment variable `{0}`")]
    MissingEnv(&'static str),

    /// Environment variable value failed validation.
    #[error("invalid value for `{name}`: {reason}")]
    InvalidEnv {
        /// Environment variable name.
        name: &'static str,
        /// Validation error detail.
        reason: String,
    },

    /// Secret file could not be read via `suyori-plugin-sdk`.
    #[error("failed to read API key secret: {0}")]
    Secret(#[from] SdkError),
}

/// Runtime configuration for the Prowlarr indexer plugin.
#[derive(Debug, Clone)]
pub struct ProwlarrConfig {
    /// Base HTTP/HTTPS URL of the Prowlarr server (e.g., `http://prowlarr:9696`).
    pub base_url: String,
    /// Prowlarr `X-Api-Key` loaded from a mounted secret file.
    pub api_key: SecretString,
    /// Upstream HTTP request timeout.
    pub timeout: Duration,
    /// Optional Prowlarr indexer IDs used to restrict searches.
    pub indexer_ids: Vec<i32>,
    /// Maximum allowed `.torrent`/`.nzb` response size in bytes.
    pub max_payload_bytes: usize,
}

impl ProwlarrConfig {
    /// Construct a configuration from a base URL and preloaded [`SecretString`].
    pub fn new(base_url: impl Into<String>, api_key: SecretString) -> Self {
        Self {
            base_url: base_url.into(),
            api_key,
            timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
            indexer_ids: Vec::new(),
            max_payload_bytes: DEFAULT_MAX_PAYLOAD_BYTES,
        }
    }

    /// Read the API key from a mounted `file://` secret.
    pub fn from_secret_file(
        base_url: impl Into<String>,
        api_key_file: &str,
    ) -> Result<Self, ProwlarrConfigError> {
        if !api_key_file.starts_with("file://") {
            return Err(ProwlarrConfigError::InvalidEnv {
                name: "PROWLARR_API_KEY_FILE",
                reason: "expected file:// secret reference".into(),
            });
        }
        let base_url = base_url.into();
        normalize_base_url(&base_url).map_err(|reason| ProwlarrConfigError::InvalidEnv {
            name: "PROWLARR_BASE_URL",
            reason,
        })?;
        let api_key = read_secret_file(api_key_file)?;
        Ok(Self::new(base_url, api_key))
    }

    /// Load configuration from standard plugin environment variables.
    ///
    /// Required variables: `PROWLARR_BASE_URL` and `PROWLARR_API_KEY_FILE`.
    pub fn from_env() -> Result<Self, ProwlarrConfigError> {
        let base_url = std::env::var("PROWLARR_BASE_URL")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .ok_or(ProwlarrConfigError::MissingEnv("PROWLARR_BASE_URL"))?;
        let api_key_file = std::env::var("PROWLARR_API_KEY_FILE")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .ok_or(ProwlarrConfigError::MissingEnv("PROWLARR_API_KEY_FILE"))?;
        let mut config = Self::from_secret_file(base_url, &api_key_file)?;

        let timeout_ms = match std::env::var("PROWLARR_TIMEOUT_MS") {
            Ok(raw) if !raw.trim().is_empty() => {
                let parsed: u64 =
                    raw.trim()
                        .parse()
                        .map_err(|err| ProwlarrConfigError::InvalidEnv {
                            name: "PROWLARR_TIMEOUT_MS",
                            reason: format!("must be a positive integer: {err}"),
                        })?;
                if parsed == 0 || parsed > 120_000 {
                    return Err(ProwlarrConfigError::InvalidEnv {
                        name: "PROWLARR_TIMEOUT_MS",
                        reason: "must be between 1 and 120000".into(),
                    });
                }
                parsed
            }
            _ => DEFAULT_TIMEOUT_MS,
        };

        let indexer_ids = match std::env::var("PROWLARR_INDEXER_IDS") {
            Ok(raw) if !raw.trim().is_empty() => raw
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(|part| {
                    part.parse::<i32>()
                        .map_err(|err| ProwlarrConfigError::InvalidEnv {
                            name: "PROWLARR_INDEXER_IDS",
                            reason: format!("invalid indexer ID `{part}`: {err}"),
                        })
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => Vec::new(),
        };

        let max_payload_bytes = match std::env::var("PROWLARR_MAX_PAYLOAD_BYTES") {
            Ok(raw) if !raw.trim().is_empty() => {
                let parsed: usize =
                    raw.trim()
                        .parse()
                        .map_err(|err| ProwlarrConfigError::InvalidEnv {
                            name: "PROWLARR_MAX_PAYLOAD_BYTES",
                            reason: format!("must be a positive integer: {err}"),
                        })?;
                if parsed == 0 {
                    return Err(ProwlarrConfigError::InvalidEnv {
                        name: "PROWLARR_MAX_PAYLOAD_BYTES",
                        reason: "must be greater than 0".into(),
                    });
                }
                parsed
            }
            _ => DEFAULT_MAX_PAYLOAD_BYTES,
        };

        config.timeout = Duration::from_millis(timeout_ms);
        config.indexer_ids = indexer_ids;
        config.max_payload_bytes = max_payload_bytes;
        Ok(config)
    }

    /// Override upstream HTTP request timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Restrict searches to specific Prowlarr indexer IDs.
    pub fn with_indexer_ids(mut self, indexer_ids: Vec<i32>) -> Self {
        self.indexer_ids = indexer_ids;
        self
    }

    /// Override the maximum payload download size in bytes.
    pub fn with_max_payload_bytes(mut self, max_payload_bytes: usize) -> Self {
        self.max_payload_bytes = max_payload_bytes;
        self
    }
}

/// Normalize a base URL so relative API paths append safely beneath any configured URL prefix.
pub(crate) fn normalize_base_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("base_url must not be empty".into());
    }
    let mut parsed = Url::parse(trimmed).map_err(|err| format!("invalid base_url: {err}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "base_url scheme `{}` is not supported (expected http or https)",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none() {
        return Err("base_url must include a host".into());
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("base_url must not contain credentials, a query, or a fragment".into());
    }
    let path = parsed.path().to_owned();
    if !path.ends_with('/') {
        parsed.set_path(&format!("{path}/"));
    }
    Ok(parsed)
}

/// Format an `egress_hosts_hint` entry (`host` or `host:port`) from a parsed base URL.
pub(crate) fn egress_host_hint(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    match url.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host.to_owned()),
    }
}

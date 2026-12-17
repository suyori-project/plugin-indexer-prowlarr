//! Generic Prowlarr v1 REST indexer plugin for Suyori.
//!
//! Exposes both a library router constructor ([`build_router`]) for in-process mounting
//! and a standalone ConnectRPC binary (`suyori-plugin-indexer-prowlarr`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod prowlarr;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{CONTENT_DISPOSITION, CONTENT_TYPE, LOCATION};
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::{Struct, value};
use suyori_contracts::connectrpc::{
    ConnectError, Encodable, RequestContext, Response, Router, ServiceRequest, ServiceResult,
};
use suyori_contracts::suyori::common::v1::MediaDomain;
use suyori_contracts::suyori::plugin::v1::{
    FetchReleasePayloadRequest, FetchReleasePayloadResponse, GetIndexerCapabilitiesRequest,
    GetIndexerCapabilitiesResponse, IndexerCapabilities, IndexerPluginService,
    IndexerPluginServiceExt, PluginCategory, PluginManifest, ReleaseProtocol, SearchByIdsRequest,
    SearchByIdsResponse,
};
use suyori_plugin_sdk::{
    ConfigValidation, HealthReport, ManifestBuilder, PluginLifecycle, PluginServer, SdkError,
    SecretString, read_secret_file,
};
use thiserror::Error;
use url::Url;

use crate::prowlarr::{
    MAX_REDIRECT_HOPS, ProwlarrExternalIds, ProwlarrHealthIssue, ProwlarrRelease, build_health_url,
    build_search_url, detect_payload_metadata, egress_host_hint, extract_episode_filter,
    format_http_error, format_search_query, is_same_origin, map_release_to_candidate,
    normalize_base_url, search_type_for_domain, validate_same_origin_url,
};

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

    /// Construct a configuration by reading the API key from a `file://` URI or local path.
    pub fn from_secret_file(
        base_url: impl Into<String>,
        api_key_file: &str,
    ) -> Result<Self, ProwlarrConfigError> {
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
        normalize_base_url(&base_url).map_err(|reason| ProwlarrConfigError::InvalidEnv {
            name: "PROWLARR_BASE_URL",
            reason,
        })?;

        let api_key_file = std::env::var("PROWLARR_API_KEY_FILE")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .ok_or(ProwlarrConfigError::MissingEnv("PROWLARR_API_KEY_FILE"))?;
        let api_key = read_secret_file(&api_key_file)?;

        let timeout_ms = match std::env::var("PROWLARR_TIMEOUT_MS") {
            Ok(raw) if !raw.trim().is_empty() => {
                let parsed: u64 =
                    raw.trim()
                        .parse()
                        .map_err(|err| ProwlarrConfigError::InvalidEnv {
                            name: "PROWLARR_TIMEOUT_MS",
                            reason: format!("must be a positive integer: {err}"),
                        })?;
                if parsed == 0 {
                    return Err(ProwlarrConfigError::InvalidEnv {
                        name: "PROWLARR_TIMEOUT_MS",
                        reason: "must be greater than 0".into(),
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

        Ok(Self {
            base_url,
            api_key,
            timeout: Duration::from_millis(timeout_ms),
            indexer_ids,
            max_payload_bytes,
        })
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

struct ProwlarrInner {
    manifest: PluginManifest,
    base_url: Result<Url, String>,
    api_key: SecretString,
    indexer_ids: Vec<i32>,
    max_payload_bytes: usize,
    http: Result<reqwest::Client, String>,
}

/// ConnectRPC handler implementing `PluginLifecycle` and `IndexerPluginService` for Prowlarr.
#[derive(Clone)]
pub struct ProwlarrPlugin {
    inner: Arc<ProwlarrInner>,
}

impl ProwlarrPlugin {
    /// Construct a new Prowlarr plugin handler from [`ProwlarrConfig`].
    pub fn new(config: ProwlarrConfig) -> Self {
        let parsed_url = normalize_base_url(&config.base_url);
        let mut builder = ManifestBuilder::new(
            "indexer_prowlarr",
            "Prowlarr Indexer",
            env!("CARGO_PKG_VERSION"),
            "AGPL-3.0-or-later",
        )
        .category(PluginCategory::PLUGIN_CATEGORY_INDEXER)
        .domain(MediaDomain::MEDIA_DOMAIN_ANIME)
        .domain(MediaDomain::MEDIA_DOMAIN_SHOW)
        .domain(MediaDomain::MEDIA_DOMAIN_MOVIE)
        .supports_batching(false);

        if let Ok(url) = &parsed_url
            && let Some(host) = egress_host_hint(url)
        {
            builder = builder.egress_host(host);
        }

        let manifest = builder.build().unwrap_or_else(|_| PluginManifest {
            id: "indexer_prowlarr".into(),
            name: "Prowlarr Indexer".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            contract_version: suyori_contracts::CONTRACT_VERSION.into(),
            license_spdx: "AGPL-3.0-or-later".into(),
            categories: vec![EnumValue::from(PluginCategory::PLUGIN_CATEGORY_INDEXER)],
            supported_domains: vec![
                EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
                EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
            ],
            ..Default::default()
        });

        let timeout = if config.timeout.is_zero() {
            Duration::from_millis(DEFAULT_TIMEOUT_MS)
        } else {
            config.timeout
        };
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!(
                "suyori-plugin-indexer-prowlarr/",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .map_err(|err| format!("failed to initialize HTTP client: {err}"));

        let max_payload_bytes = if config.max_payload_bytes == 0 {
            DEFAULT_MAX_PAYLOAD_BYTES
        } else {
            config.max_payload_bytes
        };

        Self {
            inner: Arc::new(ProwlarrInner {
                manifest,
                base_url: parsed_url,
                api_key: config.api_key,
                indexer_ids: config.indexer_ids,
                max_payload_bytes,
                http,
            }),
        }
    }

    fn ready_client(&self) -> Result<(&Url, &reqwest::Client), ConnectError> {
        let base_url = self
            .inner
            .base_url
            .as_ref()
            .map_err(|err| ConnectError::failed_precondition(err.clone()))?;
        let http = self
            .inner
            .http
            .as_ref()
            .map_err(|err| ConnectError::internal(err.clone()))?;
        Ok((base_url, http))
    }

    async fn execute_search(
        &self,
        base_url: &Url,
        http: &reqwest::Client,
        query: &str,
        search_type: &str,
        limit: u32,
    ) -> Result<Vec<ProwlarrRelease>, ConnectError> {
        let url = build_search_url(base_url, query, search_type, &self.inner.indexer_ids, limit)
            .map_err(ConnectError::internal)?;

        let resp = http
            .get(url)
            .header("X-Api-Key", self.inner.api_key.expose())
            .send()
            .await
            .map_err(|err| {
                ConnectError::unavailable(format!(
                    "Prowlarr search request failed: {}",
                    format_http_error(err)
                ))
            })?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(ConnectError::unauthenticated(
                "Prowlarr rejected configured API key",
            ));
        }
        if !status.is_success() {
            return Err(ConnectError::unavailable(format!(
                "Prowlarr search returned HTTP {}",
                status.as_u16()
            )));
        }

        resp.json::<Vec<ProwlarrRelease>>().await.map_err(|err| {
            ConnectError::internal(format!(
                "failed to decode Prowlarr search response: {}",
                format_http_error(err)
            ))
        })
    }
}

impl PluginLifecycle for ProwlarrPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.inner.manifest
    }

    async fn health_check(&self) -> HealthReport {
        let base_url = match &self.inner.base_url {
            Ok(url) => url,
            Err(err) => return HealthReport::unhealthy(err.clone()),
        };
        let http = match &self.inner.http {
            Ok(client) => client,
            Err(err) => return HealthReport::unhealthy(err.clone()),
        };
        let health_url = match build_health_url(base_url) {
            Ok(url) => url,
            Err(err) => return HealthReport::unhealthy(err),
        };

        let response = match http
            .get(health_url)
            .header("X-Api-Key", self.inner.api_key.expose())
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                return HealthReport::unhealthy(format!(
                    "Prowlarr health check failed: {}",
                    format_http_error(err)
                ));
            }
        };

        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return HealthReport::unhealthy("Prowlarr rejected API key")
                .with_detail("http_status", status.as_u16().to_string());
        }
        if !status.is_success() {
            return HealthReport::unhealthy(format!(
                "Prowlarr health endpoint returned HTTP {}",
                status.as_u16()
            ))
            .with_detail("http_status", status.as_u16().to_string());
        }

        let issues = match response.json::<Vec<ProwlarrHealthIssue>>().await {
            Ok(items) => items,
            Err(err) => {
                return HealthReport::degraded(format!(
                    "Prowlarr health response was not valid JSON: {}",
                    format_http_error(err)
                ));
            }
        };

        let mut error_count = 0usize;
        let mut warning_count = 0usize;
        let mut first_issue: Option<String> = None;

        for issue in &issues {
            let kind = issue.issue_type.trim().to_ascii_lowercase();
            match kind.as_str() {
                "error" => {
                    error_count += 1;
                    if first_issue.is_none() && !issue.message.trim().is_empty() {
                        first_issue = Some(issue.message.trim().to_owned());
                    }
                }
                "warning" => {
                    warning_count += 1;
                    if first_issue.is_none() && !issue.message.trim().is_empty() {
                        first_issue = Some(issue.message.trim().to_owned());
                    }
                }
                _ => {}
            }
        }

        let mut report = if error_count > 0 || warning_count > 0 {
            HealthReport::degraded("Prowlarr reported upstream health issues")
        } else {
            HealthReport::healthy("Prowlarr reachable and healthy")
        }
        .with_detail("issue_count", issues.len().to_string())
        .with_detail("error_count", error_count.to_string())
        .with_detail("warning_count", warning_count.to_string());

        if let Some(msg) = first_issue {
            report = report.with_detail("first_issue", msg);
        }
        report
    }

    async fn validate_config(&self, config: Option<&Struct>) -> ConfigValidation {
        let mut validation = ConfigValidation::ok();

        if let Err(err) = &self.inner.base_url {
            validation = validation.with_error(format!("runtime base_url invalid: {err}"));
        }

        let Some(cfg) = config else {
            return validation;
        };

        if let Some(val) = cfg.fields.get("base_url") {
            match &val.kind {
                Some(value::Kind::StringValue(raw)) => {
                    if let Err(err) = normalize_base_url(raw) {
                        validation = validation.with_error(err);
                    }
                }
                _ => {
                    validation = validation.with_error("base_url must be a string");
                }
            }
        }

        if let Some(val) = cfg.fields.get("timeout_ms") {
            match &val.kind {
                Some(value::Kind::NumberValue(ms)) if *ms > 0.0 && *ms <= 120_000.0 => {}
                _ => {
                    validation =
                        validation.with_error("timeout_ms must be a number between 1 and 120000");
                }
            }
        }

        if cfg.fields.contains_key("api_key") {
            validation = validation.with_warning(
                "api_key should be supplied via secret_files instead of inline YAML config",
            );
        }

        validation
    }
}

impl IndexerPluginService for ProwlarrPlugin {
    async fn get_indexer_capabilities<'a>(
        &'a self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetIndexerCapabilitiesRequest>,
    ) -> ServiceResult<impl Encodable<GetIndexerCapabilitiesResponse> + Send + use<'a>> {
        Ok(Response::new(GetIndexerCapabilitiesResponse {
            capabilities: MessageField::some(IndexerCapabilities {
                supported_domains: vec![
                    EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                    EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
                    EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
                ],
                supported_protocols: vec![
                    EnumValue::from(ReleaseProtocol::RELEASE_PROTOCOL_BITTORRENT),
                    EnumValue::from(ReleaseProtocol::RELEASE_PROTOCOL_USENET_NZB),
                ],
                supported_id_providers: vec!["imdb".into(), "tmdb".into(), "tvdb".into()],
                supports_episode_filter: true,
                supports_season_packs: true,
                ..Default::default()
            }),
            ..Default::default()
        }))
    }

    async fn search_by_ids<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SearchByIdsRequest>,
    ) -> ServiceResult<impl Encodable<SearchByIdsResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let (base_url, http) = self.ready_client()?;

        let media = req
            .media
            .as_option()
            .ok_or_else(|| ConnectError::invalid_argument("media reference is required"))?;
        let ids = ProwlarrExternalIds::from_canonical_ref(media);
        if ids.is_empty() {
            return Err(ConnectError::invalid_argument(
                "at least one supported external ID (imdb, tmdb, tvdb) is required",
            ));
        }

        let domain = media
            .domain
            .as_known()
            .unwrap_or(MediaDomain::MEDIA_DOMAIN_UNSPECIFIED);
        let (season, episode) = extract_episode_filter(req.episode.as_option());
        let search_type = search_type_for_domain(domain, req.episode.is_set());

        let primary_query = format_search_query(&ids, season, episode);
        let primary_items = self
            .execute_search(base_url, http, &primary_query, search_type, req.max_results)
            .await?;

        let mut candidates = Vec::new();
        let mut seen_ids = HashSet::new();
        for (idx, item) in primary_items.into_iter().enumerate() {
            if let Some(cand) = map_release_to_candidate(item, idx)
                && seen_ids.insert(cand.candidate_id.clone())
            {
                candidates.push(cand);
            }
        }

        let limit = usize::try_from(req.max_results).unwrap_or(usize::MAX);
        if req.include_season_packs
            && season.is_some()
            && episode.is_some()
            && (limit == 0 || candidates.len() < limit)
        {
            let pack_query = format_search_query(&ids, season, None);
            match self
                .execute_search(base_url, http, &pack_query, search_type, req.max_results)
                .await
            {
                Ok(pack_items) => {
                    let offset = candidates.len();
                    for (idx, item) in pack_items.into_iter().enumerate() {
                        if let Some(cand) = map_release_to_candidate(item, offset + idx)
                            && seen_ids.insert(cand.candidate_id.clone())
                        {
                            candidates.push(cand);
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Prowlarr season-pack supplemental search failed; returning episode results"
                    );
                }
            }
        }

        if limit > 0 && candidates.len() > limit {
            candidates.truncate(limit);
        }

        Ok(Response::new(SearchByIdsResponse {
            candidates,
            ..Default::default()
        }))
    }

    async fn fetch_release_payload<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, FetchReleasePayloadRequest>,
    ) -> ServiceResult<impl Encodable<FetchReleasePayloadResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let (base_url, http) = self.ready_client()?;

        let mut current_url = validate_same_origin_url(base_url, &req.payload_uri)?;

        let mut final_response = None;
        for hop in 0..=MAX_REDIRECT_HOPS {
            let resp = http
                .get(current_url.clone())
                .header("X-Api-Key", self.inner.api_key.expose())
                .send()
                .await
                .map_err(|err| {
                    ConnectError::unavailable(format!(
                        "Prowlarr payload fetch failed: {}",
                        format_http_error(err)
                    ))
                })?;

            let status = resp.status();
            if status.is_redirection() {
                if hop == MAX_REDIRECT_HOPS {
                    return Err(ConnectError::failed_precondition(
                        "too many redirects while fetching release payload",
                    ));
                }
                let location = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        ConnectError::unavailable("upstream redirect missing Location header")
                    })?;
                if location.trim().to_ascii_lowercase().starts_with("magnet:") {
                    return Err(ConnectError::failed_precondition(
                        "upstream redirected to a magnet URI instead of a payload file",
                    ));
                }
                let next_url = current_url.join(location.trim()).map_err(|_| {
                    ConnectError::unavailable("upstream returned invalid redirect URL")
                })?;
                if !is_same_origin(base_url, &next_url) {
                    return Err(ConnectError::permission_denied(
                        "refusing cross-origin redirect while fetching release payload",
                    ));
                }
                current_url = next_url;
                continue;
            }

            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                return Err(ConnectError::unauthenticated(
                    "Prowlarr rejected configured API key during payload fetch",
                ));
            }
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(ConnectError::not_found(
                    "release payload not found on Prowlarr",
                ));
            }
            if !status.is_success() {
                return Err(ConnectError::unavailable(format!(
                    "Prowlarr payload download returned HTTP {}",
                    status.as_u16()
                )));
            }

            final_response = Some(resp);
            break;
        }

        let mut resp = final_response.ok_or_else(|| {
            ConnectError::internal("payload fetch loop terminated without response")
        })?;

        let content_type_header = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let content_disposition = resp
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        if let Some(declared_len) = resp.content_length()
            && usize::try_from(declared_len).map_or(true, |n| n > self.inner.max_payload_bytes)
        {
            return Err(ConnectError::resource_exhausted(format!(
                "release payload exceeds maximum allowed size of {} bytes",
                self.inner.max_payload_bytes
            )));
        }

        let mut payload = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|err| {
            ConnectError::unavailable(format!(
                "failed reading Prowlarr payload body: {}",
                format_http_error(err)
            ))
        })? {
            if payload.len().saturating_add(chunk.len()) > self.inner.max_payload_bytes {
                return Err(ConnectError::resource_exhausted(format!(
                    "release payload exceeds maximum allowed size of {} bytes",
                    self.inner.max_payload_bytes
                )));
            }
            payload.extend_from_slice(&chunk);
        }

        if payload.is_empty() {
            return Err(ConnectError::unavailable(
                "Prowlarr returned an empty release payload",
            ));
        }

        let (content_type, filename) = detect_payload_metadata(
            content_type_header.as_deref(),
            content_disposition.as_deref(),
            &current_url,
            &req.candidate_id,
            &payload,
        );

        Ok(Response::new(FetchReleasePayloadResponse {
            content_type,
            payload,
            filename,
            ..Default::default()
        }))
    }
}

/// Assemble a ConnectRPC [`Router`] registering both `PluginService` and `IndexerPluginService`.
pub fn build_router(config: ProwlarrConfig) -> Router {
    let plugin = ProwlarrPlugin::new(config);
    PluginServer::with_lifecycle(plugin.clone())
        .register(|router| Arc::new(plugin).register(router))
        .into_router()
}

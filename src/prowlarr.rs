use std::collections::HashMap;

use serde::Deserialize;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Timestamp;
use suyori_contracts::connectrpc::ConnectError;
use suyori_contracts::suyori::common::v1::{CanonicalRef, EpisodeRef, MediaDomain};
use suyori_contracts::suyori::plugin::v1::{ReleaseCandidate, ReleaseProtocol};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use url::Url;

/// Maximum number of same-origin HTTP redirects followed when fetching a release payload.
pub(crate) const MAX_REDIRECT_HOPS: usize = 3;

/// Supported external IDs extracted from a canonical media reference for Prowlarr.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ProwlarrExternalIds {
    pub imdb: Option<String>,
    pub tmdb: Option<String>,
    pub tvdb: Option<String>,
}

impl ProwlarrExternalIds {
    /// Extract highest-confidence supported IDs from `CanonicalRef.external_ids`.
    pub(crate) fn from_canonical_ref(media: &CanonicalRef) -> Self {
        let mut imdb: Option<(f32, String)> = None;
        let mut tmdb: Option<(f32, String)> = None;
        let mut tvdb: Option<(f32, String)> = None;

        for ext in &media.external_ids {
            let provider = ext.provider.trim().to_ascii_lowercase();
            let raw = ext.value.trim();
            if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
                continue;
            }
            match provider.as_str() {
                "imdb" | "imdbid" | "imdb_id" => {
                    if let Some(norm) = normalize_imdb_id(raw) {
                        replace_if_higher_confidence(&mut imdb, ext.confidence, norm);
                    }
                }
                "tmdb" | "tmdbid" | "tmdb_id" => {
                    if let Some(norm) = normalize_numeric_id(raw) {
                        replace_if_higher_confidence(&mut tmdb, ext.confidence, norm);
                    }
                }
                "tvdb" | "tvdbid" | "tvdb_id" => {
                    if let Some(norm) = normalize_numeric_id(raw) {
                        replace_if_higher_confidence(&mut tvdb, ext.confidence, norm);
                    }
                }
                _ => {}
            }
        }

        Self {
            imdb: imdb.map(|(_, v)| v),
            tmdb: tmdb.map(|(_, v)| v),
            tvdb: tvdb.map(|(_, v)| v),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.imdb.is_none() && self.tmdb.is_none() && self.tvdb.is_none()
    }
}

fn replace_if_higher_confidence(slot: &mut Option<(f32, String)>, confidence: f32, value: String) {
    let replace = match slot {
        None => true,
        Some((existing, _)) => confidence > *existing,
    };
    if replace {
        *slot = Some((confidence, value));
    }
}

fn normalize_imdb_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let digits = trimmed
        .strip_prefix("tt")
        .or_else(|| trimmed.strip_prefix("TT"))
        .unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("tt{digits}"))
}

fn normalize_numeric_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(trimmed.to_owned())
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
    parsed.set_query(None);
    parsed.set_fragment(None);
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

/// Format Prowlarr ID-first search tokens from canonical IDs and optional season/episode filters.
pub(crate) fn format_search_query(
    ids: &ProwlarrExternalIds,
    season: Option<u32>,
    episode: Option<u32>,
) -> String {
    let mut tokens = Vec::new();
    if let Some(imdb) = &ids.imdb {
        tokens.push(format!("{{ImdbId:{imdb}}}"));
    }
    if let Some(tmdb) = &ids.tmdb {
        tokens.push(format!("{{TmdbId:{tmdb}}}"));
    }
    if let Some(tvdb) = &ids.tvdb {
        tokens.push(format!("{{TvdbId:{tvdb}}}"));
    }
    if let Some(s) = season {
        tokens.push(format!("{{Season:{s}}}"));
    }
    if let Some(ep) = episode {
        tokens.push(format!("{{Episode:{ep}}}"));
    }
    tokens.join(" ")
}

/// Extract optional `(season, episode)` filters from an `EpisodeRef`.
pub(crate) fn extract_episode_filter(episode: Option<&EpisodeRef>) -> (Option<u32>, Option<u32>) {
    let Some(ep) = episode else {
        return (None, None);
    };
    let ep_num = if ep.episode_number > 0 {
        Some(ep.episode_number)
    } else {
        ep.absolute_number.filter(|&n| n > 0)
    };
    (ep.season_number, ep_num)
}

/// Choose the Prowlarr `/api/v1/search` `type` parameter for the requested media domain.
pub(crate) fn search_type_for_domain(domain: MediaDomain, has_episode: bool) -> &'static str {
    match domain {
        MediaDomain::MEDIA_DOMAIN_MOVIE => "movie",
        MediaDomain::MEDIA_DOMAIN_SHOW => "tvsearch",
        MediaDomain::MEDIA_DOMAIN_ANIME => {
            if has_episode {
                "tvsearch"
            } else {
                "search"
            }
        }
        MediaDomain::MEDIA_DOMAIN_UNSPECIFIED => "search",
    }
}

/// Construct the Prowlarr `/api/v1/health` URL.
pub(crate) fn build_health_url(base_url: &Url) -> Result<Url, String> {
    base_url
        .join("api/v1/health")
        .map_err(|err| format!("failed to construct health URL: {err}"))
}

/// Construct the Prowlarr `/api/v1/search` URL with ID-first query parameters.
pub(crate) fn build_search_url(
    base_url: &Url,
    query: &str,
    search_type: &str,
    indexer_ids: &[i32],
    limit: u32,
) -> Result<Url, String> {
    let mut url = base_url
        .join("api/v1/search")
        .map_err(|err| format!("failed to construct search URL: {err}"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("query", query);
        pairs.append_pair("type", search_type);
        if limit > 0 {
            pairs.append_pair("limit", &limit.to_string());
        }
        for id in indexer_ids {
            pairs.append_pair("indexerIds", &id.to_string());
        }
    }
    Ok(url)
}

/// Prowlarr `/api/v1/health` JSON item.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ProwlarrHealthIssue {
    pub source: String,
    #[serde(rename = "type")]
    pub issue_type: String,
    pub message: String,
}

/// Prowlarr category descriptor inside `/api/v1/search` items.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ProwlarrCategory {
    pub id: i32,
    pub name: Option<String>,
}

/// Prowlarr `/api/v1/search` JSON release record.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ProwlarrRelease {
    pub guid: Option<String>,
    pub title: Option<String>,
    pub protocol: Option<String>,
    pub indexer: Option<String>,
    pub indexer_id: Option<i64>,
    pub size: Option<i64>,
    pub publish_date: Option<String>,
    pub info_hash: Option<String>,
    pub download_url: Option<String>,
    pub magnet_url: Option<String>,
    pub info_url: Option<String>,
    pub seeders: Option<i64>,
    pub leechers: Option<i64>,
    pub grabs: Option<i64>,
    pub files: Option<i64>,
    pub categories: Option<Vec<ProwlarrCategory>>,
    pub indexer_flags: Option<Vec<String>>,
}

/// Convert a Prowlarr release item into a canonical Suyori `ReleaseCandidate`.
pub(crate) fn map_release_to_candidate(
    item: ProwlarrRelease,
    index: usize,
) -> Option<ReleaseCandidate> {
    let title = item.title.unwrap_or_default().trim().to_owned();
    let protocol = match item
        .protocol
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "torrent" => ReleaseProtocol::RELEASE_PROTOCOL_BITTORRENT,
        "usenet" => ReleaseProtocol::RELEASE_PROTOCOL_USENET_NZB,
        _ => return None,
    };

    let download_url = item
        .download_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let magnet_url = item
        .magnet_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let info_hash = item
        .info_hash
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .or_else(|| magnet_url.as_deref().and_then(extract_btih_from_magnet))
        .unwrap_or_default();

    let payload_uri = download_url.clone().or_else(|| magnet_url.clone())?;
    if title.is_empty() && info_hash.is_empty() {
        return None;
    }

    let guid = item
        .guid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let candidate_id = guid
        .clone()
        .or_else(|| (!info_hash.is_empty()).then(|| info_hash.clone()))
        .unwrap_or_else(|| format!("prowlarr:{}:{index}", item.indexer_id.unwrap_or_default()));

    let indexer_name = item
        .indexer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("prowlarr")
        .to_owned();

    let size_bytes = item.size.and_then(|v| u64::try_from(v).ok()).unwrap_or(0);

    let published_at = item
        .publish_date
        .as_deref()
        .and_then(parse_rfc3339_timestamp)
        .map(MessageField::some)
        .unwrap_or_else(MessageField::none);

    let mut attributes = HashMap::new();
    if let Some(g) = guid {
        attributes.insert("prowlarr.guid".to_owned(), g);
    }
    if let Some(id) = item.indexer_id {
        attributes.insert("prowlarr.indexer_id".to_owned(), id.to_string());
    }
    if let Some(magnet) = magnet_url
        && download_url.is_some()
    {
        attributes.insert("prowlarr.magnet_url".to_owned(), magnet);
    }
    if let Some(info_url) = item
        .info_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        attributes.insert("prowlarr.info_url".to_owned(), info_url.to_owned());
    }
    if let Some(files) = item.files.and_then(|v| u32::try_from(v).ok()) {
        attributes.insert("prowlarr.files".to_owned(), files.to_string());
    }
    if let Some(cats) = item.categories
        && !cats.is_empty()
    {
        let ids: Vec<String> = cats.iter().map(|c| c.id.to_string()).collect();
        attributes.insert("prowlarr.categories".to_owned(), ids.join(","));
        let names: Vec<String> = cats
            .into_iter()
            .filter_map(|c| c.name)
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty())
            .collect();
        if !names.is_empty() {
            attributes.insert("prowlarr.category_names".to_owned(), names.join(","));
        }
    }
    if let Some(flags) = item.indexer_flags {
        let clean: Vec<String> = flags
            .into_iter()
            .map(|f| f.trim().to_owned())
            .filter(|f| !f.is_empty())
            .collect();
        if !clean.is_empty() {
            attributes.insert("prowlarr.flags".to_owned(), clean.join(","));
        }
    }

    Some(ReleaseCandidate {
        candidate_id,
        title,
        protocol: EnumValue::from(protocol),
        indexer_name,
        size_bytes,
        published_at,
        info_hash,
        payload_uri,
        seeders: item.seeders.and_then(|v| u32::try_from(v).ok()),
        leechers: item.leechers.and_then(|v| u32::try_from(v).ok()),
        grabs: item.grabs.and_then(|v| u32::try_from(v).ok()),
        languages: Vec::new(),
        attributes: attributes.into_iter().collect(),
        ..Default::default()
    })
}

/// Extract a BitTorrent v1/v2 infohash (`xt=urn:btih:...`) from a `magnet:` URI.
pub(crate) fn extract_btih_from_magnet(uri: &str) -> Option<String> {
    let parsed = Url::parse(uri).ok()?;
    if parsed.scheme() != "magnet" {
        return None;
    }
    for (k, v) in parsed.query_pairs() {
        if k.eq_ignore_ascii_case("xt") {
            let lower = v.to_ascii_lowercase();
            if let Some(hash) = lower.strip_prefix("urn:btih:") {
                let clean = hash.trim();
                if !clean.is_empty() {
                    return Some(clean.to_owned());
                }
            }
        }
    }
    None
}

/// Parse an RFC 3339 timestamp string into a Protobuf `Timestamp`.
pub(crate) fn parse_rfc3339_timestamp(raw: &str) -> Option<Timestamp> {
    let dt = OffsetDateTime::parse(raw.trim(), &Rfc3339).ok()?;
    Some(Timestamp {
        seconds: dt.unix_timestamp(),
        nanos: i32::try_from(dt.nanosecond()).unwrap_or(0),
        ..Default::default()
    })
}

/// Resolve and validate that a requested payload URI is HTTP/HTTPS and same-origin with `base_url`.
pub(crate) fn validate_same_origin_url(base_url: &Url, raw_uri: &str) -> Result<Url, ConnectError> {
    let trimmed = raw_uri.trim();
    if trimmed.is_empty() {
        return Err(ConnectError::invalid_argument(
            "payload_uri must not be empty",
        ));
    }
    if trimmed.to_ascii_lowercase().starts_with("magnet:") {
        return Err(ConnectError::invalid_argument(
            "magnet URIs cannot be fetched as release payload files",
        ));
    }

    let resolved = if trimmed.starts_with('/') {
        base_url
            .join(trimmed)
            .map_err(|_| ConnectError::invalid_argument("invalid relative payload_uri"))?
    } else {
        Url::parse(trimmed)
            .map_err(|_| ConnectError::invalid_argument("invalid payload_uri URL"))?
    };

    if !matches!(resolved.scheme(), "http" | "https") {
        return Err(ConnectError::invalid_argument(format!(
            "unsupported payload_uri scheme `{}`",
            resolved.scheme()
        )));
    }
    if !is_same_origin(base_url, &resolved) {
        return Err(ConnectError::permission_denied(
            "payload_uri origin does not match configured Prowlarr base_url",
        ));
    }

    Ok(resolved)
}

/// Check whether two URLs share identical scheme, host, and effective port.
pub(crate) fn is_same_origin(expected: &Url, candidate: &Url) -> bool {
    expected.scheme() == candidate.scheme()
        && expected.host() == candidate.host()
        && expected.port_or_known_default() == candidate.port_or_known_default()
}

/// Infer canonical content type and safe filename for a downloaded `.torrent` or `.nzb` payload.
pub(crate) fn detect_payload_metadata(
    content_type_header: Option<&str>,
    content_disposition: Option<&str>,
    final_url: &Url,
    candidate_id: &str,
    payload: &[u8],
) -> (String, String) {
    let header_ct = content_type_header
        .and_then(|raw| raw.split(';').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let (content_type, default_ext) = match header_ct.as_deref() {
        Some("application/x-bittorrent") => ("application/x-bittorrent".to_owned(), "torrent"),
        Some("application/x-nzb") => ("application/x-nzb".to_owned(), "nzb"),
        Some(other) if other.contains("xml") && looks_like_nzb(payload) => {
            ("application/x-nzb".to_owned(), "nzb")
        }
        _ if looks_like_nzb(payload) => ("application/x-nzb".to_owned(), "nzb"),
        _ if looks_like_torrent(payload) => ("application/x-bittorrent".to_owned(), "torrent"),
        Some(other) => (other.to_owned(), "bin"),
        None => ("application/octet-stream".to_owned(), "bin"),
    };

    let filename = content_disposition
        .and_then(parse_content_disposition_filename)
        .or_else(|| {
            final_url
                .query_pairs()
                .find(|(k, _)| k.eq_ignore_ascii_case("file"))
                .map(|(_, v)| sanitize_filename(&v))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            final_url
                .path_segments()
                .and_then(|mut segs| segs.next_back())
                .map(sanitize_filename)
                .filter(|s| s.ends_with(".torrent") || s.ends_with(".nzb"))
        })
        .unwrap_or_else(|| {
            let base = sanitize_filename(candidate_id);
            let stem = if base.is_empty() { "release" } else { &base };
            format!("{stem}.{default_ext}")
        });

    (content_type, filename)
}

fn looks_like_torrent(bytes: &[u8]) -> bool {
    bytes.starts_with(b"d")
}

fn looks_like_nzb(bytes: &[u8]) -> bool {
    let trimmed = trim_ascii_start(bytes);
    trimmed.starts_with(b"<?xml") || trimmed.starts_with(b"<nzb")
}

fn trim_ascii_start(bytes: &[u8]) -> &[u8] {
    let idx = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[idx..]
}

fn parse_content_disposition_filename(header: &str) -> Option<String> {
    for part in header.split(';').skip(1) {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("filename=") {
            let value = trimmed
                .get(9..)
                .unwrap_or_default()
                .trim()
                .trim_matches('"');
            let clean = sanitize_filename(value);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

fn sanitize_filename(raw: &str) -> String {
    let last_segment = raw.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    last_segment
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\' && *c != '\0')
        .take(180)
        .collect()
}

/// Format a `reqwest::Error` without exposing URLs or query strings.
pub(crate) fn format_http_error(err: reqwest::Error) -> String {
    err.without_url().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use suyori_contracts::suyori::common::v1::ExternalId;

    #[test]
    fn formats_id_first_tokens_with_season_and_episode() {
        let media = CanonicalRef {
            canonical_id: "0194f000-0000-7000-8000-000000000001".into(),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
            external_ids: vec![
                ExternalId {
                    provider: "imdb".into(),
                    value: "0903747".into(),
                    confidence: 0.9,
                    ..Default::default()
                },
                ExternalId {
                    provider: "tvdb".into(),
                    value: "81189".into(),
                    confidence: 1.0,
                    ..Default::default()
                },
                ExternalId {
                    provider: "tmdb".into(),
                    value: "1396".into(),
                    confidence: 0.95,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let ids = ProwlarrExternalIds::from_canonical_ref(&media);
        let query = format_search_query(&ids, Some(1), Some(5));
        assert_eq!(
            query,
            "{ImdbId:tt0903747} {TmdbId:1396} {TvdbId:81189} {Season:1} {Episode:5}"
        );
    }

    #[test]
    fn enforces_same_origin_and_rejects_magnet_for_payload_fetch() {
        let base = normalize_base_url("http://prowlarr.example.invalid:9696").expect("base");
        assert!(
            validate_same_origin_url(
                &base,
                "http://prowlarr.example.invalid:9696/1/download?file=test.torrent"
            )
            .is_ok()
        );
        assert!(validate_same_origin_url(&base, "/1/download?file=test.torrent").is_ok());
        assert!(
            validate_same_origin_url(&base, "http://evil.example.invalid:9696/1/download").is_err()
        );
        assert!(validate_same_origin_url(&base, "magnet:?xt=urn:btih:abcdef0123456789").is_err());
    }
}

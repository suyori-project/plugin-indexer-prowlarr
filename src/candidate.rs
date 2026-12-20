use std::collections::HashMap;

use serde::Deserialize;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Timestamp;
use suyori_contracts::suyori::plugin::v1::{ReleaseCandidate, ReleaseProtocol};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use url::Url;

use crate::{download::public_url, magnet::Topic};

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

fn safe_reference(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    if let Ok(mut url) = Url::parse(raw) {
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        url.set_fragment(None);
        url.set_query(None);
        return Some(url.into());
    }
    (!raw.contains(['?', '&', '=', '#'])).then(|| raw.to_owned())
}

pub(super) fn candidate(base: &Url, item: ProwlarrRelease, key: &str) -> Option<ReleaseCandidate> {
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

    let torrent = protocol == ReleaseProtocol::RELEASE_PROTOCOL_BITTORRENT;
    let topic = if torrent {
        item.info_hash
            .as_deref()
            .and_then(Topic::from_hash)
            .or_else(|| item.magnet_url.as_deref().and_then(Topic::from_uri))
            .or_else(|| item.download_url.as_deref().and_then(Topic::from_uri))
    } else {
        None
    };
    let info_hash = topic
        .as_ref()
        .map(|topic| topic.hash().to_owned())
        .unwrap_or_default();
    let download = item
        .download_url
        .as_deref()
        .and_then(|s| public_url(base, s, topic.as_ref()));
    let magnet = if torrent {
        topic.as_ref().map(Topic::uri).or_else(|| {
            item.magnet_url
                .as_deref()
                .and_then(|s| public_url(base, s, None))
        })
    } else {
        None
    };
    let payload_uri = download.or_else(|| magnet.clone())?;
    if title.is_empty() && info_hash.is_empty() {
        return None;
    }

    let guid = item.guid.as_deref().and_then(safe_reference);
    let candidate_id = guid
        .clone()
        .or_else(|| (!info_hash.is_empty()).then(|| info_hash.clone()))
        .unwrap_or_else(|| format!("prowlarr:{}:{title}", item.indexer_id.unwrap_or_default()));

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

    if let Some(magnet) = magnet
        && magnet != payload_uri
    {
        attributes.insert("prowlarr.magnet_url".to_owned(), magnet);
    }
    if let Some(info) = item.info_url.as_deref().and_then(safe_reference) {
        attributes.insert("prowlarr.info_url".to_owned(), info);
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

    if !key.is_empty()
        && [&title, &candidate_id, &indexer_name, &payload_uri]
            .into_iter()
            .chain(attributes.values())
            .any(|s| s.contains(key))
    {
        return None;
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

/// Parse an RFC 3339 timestamp string into a Protobuf `Timestamp`.
pub(crate) fn parse_rfc3339_timestamp(raw: &str) -> Option<Timestamp> {
    let dt = OffsetDateTime::parse(raw.trim(), &Rfc3339).ok()?;
    Some(Timestamp {
        seconds: dt.unix_timestamp(),
        nanos: i32::try_from(dt.nanosecond()).unwrap_or(0),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_search_returns_a_secret_free_download_and_a_canonical_magnet() {
        let base = Url::parse("http://prowlarr.example.invalid:9696/").expect("base");
        let mut entries: Vec<ProwlarrRelease> =
            serde_json::from_str(include_str!("../tests/fixtures/prowlarr-v1-search.json"))
                .expect("captured release list");
        let mut item = entries.pop().expect("one release");
        item.guid = Some("https://example.invalid/release/1?apiKey=REDACTED".into());
        let release = candidate(&base, item, "REDACTED").expect("valid candidate");
        assert_eq!(release.attributes["prowlarr.categories"], "5040,105040");
        assert_eq!(release.attributes["prowlarr.files"], "3");
        assert_eq!(release.attributes["prowlarr.category_names"], "TV/HD");
        assert_eq!(release.candidate_id, "https://example.invalid/release/1");
        assert_eq!(
            release.attributes["prowlarr.magnet_url"],
            format!("magnet:?xt=urn:btih:{}", release.info_hash)
        );
        assert!(
            release
                .payload_uri
                .contains("/1/download?link=opaquedownloadUrl&file=")
        );
        assert!(
            release
                .payload_uri
                .ends_with(&format!("#urn:btih:{}", release.info_hash))
        );
        assert!(!format!("{release:?}").contains("REDACTED"));
    }
    #[test]
    fn base32_magnets_and_hash_only_external_torrents_are_resolved_locally() {
        let base = Url::parse("https://example.invalid/").expect("base");
        for url in [
            "https://outside.invalid/release",
            "magnet:?xt=urn:btih:AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH",
        ] {
            let release = candidate(
                &base,
                ProwlarrRelease {
                    title: Some("Example".into()),
                    protocol: Some("torrent".into()),
                    download_url: Some(url.into()),
                    info_hash: url
                        .starts_with("https:")
                        .then(|| "AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH".into()),
                    ..Default::default()
                },
                "",
            )
            .expect("valid torrent");
            assert_eq!(
                release.info_hash,
                "0123456789abcdef0123456789abcdef01234567"
            );
            assert_eq!(
                release.payload_uri,
                format!("magnet:?xt=urn:btih:{}", release.info_hash)
            );
        }
    }
}

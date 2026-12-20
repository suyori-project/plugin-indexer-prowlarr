use suyori_contracts::connectrpc::ConnectError;
use suyori_contracts::suyori::common::v1::{CanonicalRef, EpisodeRef, MediaDomain};
use url::Url;

use crate::title::Title;

/// Supported external IDs extracted from a canonical media reference for Prowlarr.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ProwlarrExternalIds {
    pub imdb: Option<String>,
    pub tmdb: Option<String>,
    pub tvdb: Option<String>,
    anime: bool,
}

impl ProwlarrExternalIds {
    /// Extract highest-confidence supported IDs from `CanonicalRef.external_ids`.
    pub(crate) fn from_canonical_ref(media: &CanonicalRef) -> Self {
        let mut imdb: Option<(f32, String)> = None;
        let mut tmdb: Option<(f32, String)> = None;
        let mut anime = false;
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
                "anidb" | "anidb_id" | "anidbid" | "mal" | "mal_id" | "malid" | "myanimelist"
                | "anilist" | "anilist_id" | "anilistid"
                    if normalize_numeric_id(raw).is_some() =>
                {
                    anime = true
                }
                _ => {}
            }
        }

        Self {
            anime,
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
    if !digits.parse::<u64>().is_ok_and(|v| v > 0) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("tt{digits}"))
}

fn normalize_numeric_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.parse::<i32>().is_ok_and(|v| v > 0) || !trimmed.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub(super) struct Query {
    ids: ProwlarrExternalIds,
    kind: &'static str,
    pub(super) title: Option<Title>,
    pub(super) season: Option<u32>,
    pub(super) episode: Option<u32>,
}

impl Query {
    pub(super) fn new(
        media: &CanonicalRef,
        episode: Option<&EpisodeRef>,
        search_title: &str,
    ) -> Result<Self, ConnectError> {
        let mut ids = ProwlarrExternalIds::from_canonical_ref(media);
        let (season, number) = extract_episode_filter(episode);
        let domain = media.domain.as_known();
        let kind = match domain {
            Some(MediaDomain::MEDIA_DOMAIN_MOVIE) => {
                ids.tvdb = None;
                if episode.is_some() {
                    return Err(ConnectError::invalid_argument(
                        "movies do not have episodes",
                    ));
                }
                "movie"
            }
            Some(MediaDomain::MEDIA_DOMAIN_SHOW | MediaDomain::MEDIA_DOMAIN_ANIME) => "tvsearch",
            _ => {
                return Err(ConnectError::invalid_argument(
                    "valid media domain required",
                ));
            }
        };
        let title = if ids.is_empty() {
            if domain != Some(MediaDomain::MEDIA_DOMAIN_ANIME)
                || !ids.anime
                || media.canonical_id.trim().is_empty()
            {
                return Err(ConnectError::invalid_argument(
                    "supported external IDs required",
                ));
            }
            Some(Title::new(search_title)?)
        } else {
            None
        };
        Ok(Self {
            ids,
            kind,
            title,
            season,
            episode: number,
        })
    }

    pub(super) fn url(
        &self,
        base: &Url,
        indexers: &[i32],
        offset: u32,
        limit: u32,
    ) -> Result<Url, ConnectError> {
        let mut url = base
            .join("api/v1/search")
            .map_err(|_| ConnectError::internal("invalid search endpoint"))?;
        let mut tokens = format_search_query(&self.ids, self.season, self.episode);
        if let Some(title) = &self.title {
            tokens = format!("{} {tokens}", title.query).trim_end().to_owned();
        }
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("query", &tokens)
            .append_pair("type", self.kind)
            .append_pair("limit", &limit.to_string())
            .append_pair("offset", &offset.to_string());
        for id in indexers {
            pairs.append_pair("indexerIds", &id.to_string());
        }
        drop(pairs);
        Ok(url)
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

#[cfg(test)]
mod tests {
    use super::*;
    use suyori_contracts::buffa::EnumValue;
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
    fn canonical_anime_title_requires_a_known_id_and_is_only_a_fallback() {
        let mut media = CanonicalRef {
            domain: MediaDomain::MEDIA_DOMAIN_ANIME.into(),
            canonical_id: "anime".into(),
            ..Default::default()
        };
        assert!(Query::new(&media, None, "Example").is_err());
        for provider in ["anidb", "mal", "anilist"] {
            media.external_ids = vec![ExternalId {
                provider: provider.into(),
                value: "23".into(),
                ..Default::default()
            }];
            assert!(Query::new(&media, None, "").is_err());
            let query = Query::new(&media, None, "Example").expect("anime fallback");
            assert!(query.title.is_some());
        }
        media.external_ids.push(ExternalId {
            provider: "tvdb".into(),
            value: "321".into(),
            ..Default::default()
        });
        assert!(
            Query::new(&media, None, "Example")
                .expect("tvdb direct")
                .title
                .is_none()
        );
        media.canonical_id.clear();
        media.external_ids.pop();
        assert!(Query::new(&media, None, "Example").is_err());
    }
}

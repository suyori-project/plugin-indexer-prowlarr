use std::collections::HashSet;

use suyori_contracts::connectrpc::ConnectError;
use suyori_contracts::suyori::plugin::v1::{
    ReleaseCandidate, SearchByIdsRequest, SearchByIdsResponse,
};

use crate::{
    ProwlarrPlugin,
    candidate::{ProwlarrRelease, candidate},
    query::Query,
};

const PAGE_SIZE: u32 = 100;
const MAX_RESULTS: u32 = 1000;

#[derive(Default)]
struct Results {
    seen: HashSet<String>,
    candidates: Vec<ReleaseCandidate>,
}

impl ProwlarrPlugin {
    pub(super) async fn search(
        &self,
        req: SearchByIdsRequest,
    ) -> Result<SearchByIdsResponse, ConnectError> {
        let media = req
            .media
            .as_option()
            .ok_or_else(|| ConnectError::invalid_argument("media reference is required"))?;
        let mut query = Query::new(media, req.episode.as_option(), &req.search_title)?;
        let limit = if req.max_results == 0 {
            PAGE_SIZE
        } else {
            req.max_results.min(MAX_RESULTS)
        };
        let mut results = Results::default();
        self.pages(&query, limit, &mut results).await?;
        if req.include_season_packs
            && query.season.is_some()
            && query.episode.take().is_some()
            && results.candidates.len() < limit as usize
            && let Err(error) = self.pages(&query, limit, &mut results).await
        {
            if results.candidates.is_empty()
                || matches!(
                    error.code,
                    suyori_contracts::connectrpc::ErrorCode::Unauthenticated
                        | suyori_contracts::connectrpc::ErrorCode::ResourceExhausted
                )
            {
                return Err(error);
            }
            tracing::warn!("Prowlarr supplemental search failed, using episode results");
        }
        Ok(SearchByIdsResponse {
            candidates: results.candidates,
            ..Default::default()
        })
    }

    async fn pages(
        &self,
        query: &Query,
        limit: u32,
        results: &mut Results,
    ) -> Result<(), ConnectError> {
        let (base, _) = self.ready_client()?;
        let page_size = PAGE_SIZE.min(limit);
        let mut offset = 0;
        let mut scanned = HashSet::new();
        for _ in 0..MAX_RESULTS / PAGE_SIZE {
            let url = query.url(base, &self.inner.indexer_ids, offset, page_size)?;
            let items: Vec<ProwlarrRelease> = self.json(url).await?;
            let count = items.len();
            let seen_before = scanned.len();
            for item in items {
                let Some(release) = candidate(base, item, self.inner.api_key.expose()) else {
                    continue;
                };
                if !scanned.insert(release.candidate_id.clone())
                    || results.seen.contains(&release.candidate_id)
                {
                    continue;
                }
                if let Some(title) = &query.title
                    && !title.matches(&release.title, query.season, query.episode)
                {
                    continue;
                }
                results.seen.insert(release.candidate_id.clone());
                results.candidates.push(release);
                if results.candidates.len() == limit as usize {
                    return Ok(());
                }
            }
            if count < page_size as usize || scanned.len() == seen_before {
                break;
            }
            offset = offset.saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
        }
        Ok(())
    }
}

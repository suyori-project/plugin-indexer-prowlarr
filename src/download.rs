use reqwest::header::{CONTENT_DISPOSITION, LOCATION};
use suyori_contracts::connectrpc::ConnectError;
use suyori_contracts::suyori::plugin::v1::{
    FetchReleasePayloadRequest, FetchReleasePayloadResponse,
};
use url::Url;

use crate::{
    ProwlarrPlugin,
    magnet::Topic,
    payload::{payload_metadata, sanitize_filename},
    request::{Access, read_limited},
};

const MAX_REDIRECTS: usize = 3;

fn check_origin(base: &Url, url: &Url) -> Result<(), ConnectError> {
    if base.origin() != url.origin() || !url.username().is_empty() || url.password().is_some() {
        return Err(ConnectError::permission_denied(
            "payload origin does not match Prowlarr",
        ));
    }
    Ok(())
}

/// Preserve only the Prowlarr v1 download link and filename on API calls.
fn proxy(base: &Url, mut url: Url) -> Result<Url, ConnectError> {
    check_origin(base, &url)?;
    let route = url
        .path()
        .strip_prefix(base.path())
        .and_then(|v| v.strip_suffix("/download"));
    if !route.is_some_and(|s| s.parse::<u32>().is_ok_and(|id| id > 0)) {
        return Err(ConnectError::permission_denied(
            "expected a Prowlarr download endpoint",
        ));
    }
    let mut allowed = Vec::new();
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "link"
                if !value.is_empty()
                    && value
                        .bytes()
                        .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'-' | b'_' | b'=')) =>
            {
                allowed.push(("link", value.into_owned()))
            }
            "file" if !value.contains(['?', '#', '&']) => {
                allowed.push(("file", sanitize_filename(&value)))
            }
            _ => {}
        }
    }
    url.set_fragment(None);
    url.set_query(None);
    if !allowed.is_empty() {
        url.query_pairs_mut().extend_pairs(allowed);
    }
    Ok(url)
}

fn file_type(url: &Url) -> Option<&'static str> {
    let path = url.path().to_ascii_lowercase();
    if path.ends_with(".nzb") {
        Some("application/x-nzb")
    } else if path.ends_with(".torrent") {
        Some("application/x-bittorrent")
    } else {
        None
    }
}

// Static redirects can leave the reverse proxy's path prefix, but can never
// send its key or transition back to a credentialed route.
fn redirect(base: &Url, current: &Url, mut next: Url) -> Result<Url, ConnectError> {
    check_origin(base, &next)?;
    let file = file_type(&next);
    if file_type(current).is_some_and(|kind| Some(kind) != file) {
        return Err(ConnectError::permission_denied("unexpected file redirect"));
    }
    if file.is_some() {
        next.set_query(None);
        next.set_fragment(None);
        return Ok(next);
    }
    proxy(base, next)
}

fn resolve(base: &Url, raw: &str) -> Result<Url, ConnectError> {
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err(ConnectError::invalid_argument("invalid payload URI"));
    }
    base.join(raw)
        .map_err(|_| ConnectError::invalid_argument("invalid payload URI"))
}

pub(super) fn public_url(base: &Url, raw: &str, topic: Option<&Topic>) -> Option<String> {
    let mut url = proxy(base, resolve(base, raw).ok()?).ok()?;
    if let Some(topic) = topic {
        // An exact-topic fragment carries a safe fallback across stateless RPCs.
        // It never goes to the upstream server.
        url.set_fragment(Some(&topic.urn()));
    }
    Some(url.into())
}

fn fallback(
    topic: Option<&Topic>,
    max: usize,
) -> Result<FetchReleasePayloadResponse, ConnectError> {
    let topic = topic.ok_or_else(|| {
        ConnectError::permission_denied("external download has no safe torrent topic")
    })?;
    let payload = format!("{}\r\n", topic.uri()).into_bytes();
    if payload.len() > max {
        return Err(ConnectError::resource_exhausted(
            "magnet exceeds configured size limit",
        ));
    }
    Ok(FetchReleasePayloadResponse {
        content_type: "text/uri-list".into(),
        filename: "release.magnet".into(),
        payload,
        ..Default::default()
    })
}

impl ProwlarrPlugin {
    pub(super) async fn download(
        &self,
        req: FetchReleasePayloadRequest,
    ) -> Result<FetchReleasePayloadResponse, ConnectError> {
        let (base, _) = self.ready_client()?;
        let max = self.inner.max_payload_bytes;
        let url = resolve(base, req.payload_uri.trim())?;
        if url.scheme() == "magnet" {
            let topic = Topic::from_uri(url.as_str())
                .ok_or_else(|| ConnectError::invalid_argument("invalid magnet topic"))?;
            return fallback(Some(&topic), max);
        }
        let topic = url.fragment().and_then(Topic::from_urn);
        let mut current = proxy(base, url)?;
        for hop in 0..=MAX_REDIRECTS {
            let expected = file_type(&current);
            let access = if expected.is_some() {
                Access::File
            } else {
                Access::Api
            };
            let response = self.get(current.clone(), access).await?;
            if response.status().is_redirection() {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|h| h.to_str().ok())
                    .ok_or_else(|| ConnectError::unavailable("missing redirect location"))?;
                let next = resolve(&current, location)?;
                if next.scheme() == "magnet" {
                    let redirected = Topic::from_uri(next.as_str()).ok_or_else(|| {
                        ConnectError::failed_precondition("invalid magnet redirect")
                    })?;
                    if topic.as_ref().is_some_and(|known| known != &redirected) {
                        return Err(ConnectError::failed_precondition(
                            "redirect changed torrent identity",
                        ));
                    }
                    return fallback(Some(&redirected), max);
                }
                if matches!(next.scheme(), "https" | "http") && next.origin() != base.origin() {
                    return fallback(topic.as_ref(), max);
                }
                if hop == MAX_REDIRECTS {
                    break;
                }
                current = redirect(base, &current, next)?;
                if topic.is_some() && file_type(&current) == Some("application/x-nzb") {
                    return Err(ConnectError::failed_precondition(
                        "redirect changed release protocol",
                    ));
                }
                continue;
            }
            let disposition = response
                .headers()
                .get(CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let payload = read_limited(response, max).await?;
            let (content_type, filename) = payload_metadata(
                disposition.as_deref(),
                &current,
                &req.candidate_id,
                &payload,
            )?;
            if expected.is_some_and(|kind| kind != content_type) {
                return Err(ConnectError::unavailable(
                    "release type does not match file extension",
                ));
            }
            return Ok(FetchReleasePayloadResponse {
                content_type,
                payload,
                filename,
                ..Default::default()
            });
        }
        Err(ConnectError::failed_precondition(
            "too many Prowlarr redirects",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_proxy_routes_can_lead_to_file_requests() {
        let base = Url::parse("https://example.invalid/gateway/").expect("base");
        let api = base.join("1/download?link=opaque").expect("API");
        let raw = "/files/release.nzb?apiKey=redacted&token=redacted#extra";
        assert!(public_url(&base, raw, None).is_none());
        let file = redirect(&base, &api, base.join(raw).expect("file")).expect("redirect");
        assert_eq!(file.as_str(), "https://example.invalid/files/release.nzb");
        assert!(redirect(&base, &file, api.clone()).is_err());
        for path in [
            "/files/release.html",
            "//other.invalid/file.nzb",
            "//user@example.invalid/file.nzb",
            "/1/download",
        ] {
            assert!(redirect(&base, &api, base.join(path).expect("path")).is_err());
        }
        let torrent = redirect(
            &base,
            &api,
            base.join("/files/release.torrent").expect("torrent"),
        )
        .expect("redirect");
        assert!(redirect(&base, &file, torrent).is_err());
    }

    #[test]
    fn proxy_only_accepts_download_endpoints_under_the_configured_prefix() {
        let base = Url::parse("https://example.invalid/prefix/").expect("base");
        for bad in [
            "/1/download",
            "//external.invalid/prefix/1/download",
            "/prefix/api/v1/config",
            "/prefix/1/download/../config",
            "https://user@example.invalid/prefix/1/download",
        ] {
            assert!(public_url(&base, bad, None).is_none());
        }
        let url = "1/download?APIKEY=redacted&link=opaque_a-1&token=redacted&file=something.torrent#ignored";
        assert_eq!(
            public_url(&base, url, None).as_deref(),
            Some(
                "https://example.invalid/prefix/1/download?link=opaque_a-1&file=something.torrent"
            )
        );
    }
}

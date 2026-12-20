use reqwest::{Response, StatusCode, header::HeaderValue};
use serde::de::DeserializeOwned;
use suyori_contracts::connectrpc::ConnectError;
use url::Url;

use crate::ProwlarrPlugin;

pub(super) enum Access {
    Api,
    File,
}

const MAX_JSON: usize = 8 * 1024 * 1024;

impl ProwlarrPlugin {
    pub(super) async fn get(&self, url: Url, access: Access) -> Result<Response, ConnectError> {
        let (base, client) = self.ready_client()?;
        if url.origin() != base.origin() || !url.username().is_empty() || url.password().is_some() {
            return Err(ConnectError::permission_denied("invalid Prowlarr origin"));
        }
        self.inner.cooldown.check()?;
        let mut request = client.get(url);
        if matches!(access, Access::Api) {
            let mut key = HeaderValue::from_str(self.inner.api_key.expose())
                .map_err(|_| ConnectError::failed_precondition("invalid Prowlarr credential"))?;
            key.set_sensitive(true);
            request = request.header("X-Api-Key", key);
        }
        let response = request
            .send()
            .await
            .map_err(|_| ConnectError::unavailable("Prowlarr request failed"))?;

        match response.status() {
            StatusCode::TOO_MANY_REQUESTS => Err(self.inner.cooldown.record(response.headers())),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(ConnectError::unauthenticated(
                "Prowlarr rejected configured API key",
            )),
            StatusCode::NOT_FOUND => Err(ConnectError::not_found("Prowlarr resource not found")),
            status if status.is_success() || status.is_redirection() => Ok(response),
            status => Err(ConnectError::unavailable(format!(
                "Prowlarr returned HTTP {}",
                status.as_u16()
            ))),
        }
    }

    pub(super) async fn json<T: DeserializeOwned>(&self, url: Url) -> Result<T, ConnectError> {
        let response = self.get(url, Access::Api).await?;
        if response.status().is_redirection() {
            return Err(ConnectError::unavailable(
                "unexpected Prowlarr API redirect",
            ));
        }
        let data = read_limited(response, MAX_JSON).await?;
        serde_json::from_slice(&data)
            .map_err(|_| ConnectError::unavailable("invalid Prowlarr response"))
    }
}

pub(super) async fn read_limited(
    mut response: Response,
    max: usize,
) -> Result<Vec<u8>, ConnectError> {
    let limit_error = || ConnectError::resource_exhausted("response exceeds configured size limit");
    if response
        .content_length()
        .is_some_and(|len| len > max as u64)
    {
        return Err(limit_error());
    }
    let mut result = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ConnectError::unavailable("truncated upstream response"))?
    {
        if chunk.len() > max - result.len() {
            return Err(limit_error());
        }
        result.extend_from_slice(&chunk);
    }
    Ok(result)
}

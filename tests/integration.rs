//! Integration and contract conformance tests for `suyori-plugin-indexer-prowlarr`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use http::Uri;
use serde_json::json;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::connectrpc::client::{ClientConfig, ServiceTransport};
use suyori_contracts::connectrpc::{ConnectRpcService, ErrorCode, Protocol};
use suyori_contracts::suyori::common::v1::{
    CanonicalRef, EpisodeRef, ExternalId, HealthState, MediaDomain,
};
use suyori_contracts::suyori::plugin::v1::{
    FetchReleasePayloadRequest, GetIndexerCapabilitiesRequest, GetManifestRequest,
    HealthCheckRequest, IndexerPluginServiceClient, PluginCategory, PluginServiceClient,
    ReleaseProtocol, SearchByIdsRequest,
};
use suyori_plugin_indexer_prowlarr::{ProwlarrConfig, build_router};
use suyori_plugin_sdk::SecretString;
use suyori_plugin_sdk::conformance::assert_plugin_conformance;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const TEST_API_KEY: &str = "test-prowlarr-key";

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
}

struct MockResponse {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
}

struct MockProwlarrState {
    health_body: String,
    requests: Vec<RecordedRequest>,
}

struct MockProwlarrServer {
    addr: SocketAddr,
    state: Arc<Mutex<MockProwlarrState>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl MockProwlarrServer {
    async fn start(health_body: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock Prowlarr listener");
        let addr = listener.local_addr().expect("mock local_addr");
        let state = Arc::new(Mutex::new(MockProwlarrState {
            health_body,
            requests: Vec::new(),
        }));
        let state_clone = Arc::clone(&state);
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else { break };
                        let state = Arc::clone(&state_clone);
                        let addr_str = addr.to_string();
                        tokio::spawn(async move {
                            let Some(req) = read_http_request(&mut stream).await else {
                                return;
                            };
                            let resp = handle_mock_request(&state, &addr_str, req);
                            let mut raw = format!(
                                "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                                resp.status,
                                resp.reason,
                                resp.content_type,
                                resp.body.len()
                            )
                            .into_bytes();
                            for (k, v) in resp.extra_headers {
                                raw.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
                            }
                            raw.extend_from_slice(b"\r\n");
                            raw.extend_from_slice(&resp.body);
                            let _ = stream.write_all(&raw).await;
                            let _ = stream.shutdown().await;
                        });
                    }
                }
            }
        });

        Self {
            addr,
            state,
            shutdown_tx: Some(shutdown_tx),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().expect("lock mock state").requests.clone()
    }
}

impl Drop for MockProwlarrServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<RecordedRequest> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 32 * 1024 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let first_line = lines.next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    Some(RecordedRequest {
        method,
        target,
        headers,
    })
}

fn handle_mock_request(
    state: &Arc<Mutex<MockProwlarrState>>,
    addr: &str,
    req: RecordedRequest,
) -> MockResponse {
    let authorized = req
        .headers
        .get("x-api-key")
        .is_some_and(|v| v == TEST_API_KEY);

    let health_body = {
        let mut guard = state.lock().expect("lock state");
        guard.requests.push(req.clone());
        guard.health_body.clone()
    };

    if !authorized {
        return MockResponse {
            status: 401,
            reason: "Unauthorized",
            content_type: "application/json",
            extra_headers: Vec::new(),
            body: br#"{"error":"Unauthorized"}"#.to_vec(),
        };
    }

    let (path, query) = req
        .target
        .split_once('?')
        .unwrap_or((req.target.as_str(), ""));

    match path {
        "/api/v1/health" => MockResponse {
            status: 200,
            reason: "OK",
            content_type: "application/json",
            extra_headers: Vec::new(),
            body: health_body.into_bytes(),
        },
        "/api/v1/search" => {
            let is_pack_query = !query.contains("Episode");
            let payload = if is_pack_query {
                json!([
                    {
                        "guid": "prowlarr-pack-1",
                        "title": "Example.Series.S01.1080p.WEB-DL.x265-GRP",
                        "protocol": "torrent",
                        "indexer": "ExampleTorrentIndexer",
                        "indexerId": 1,
                        "size": 12884901888_i64,
                        "publishDate": "2025-02-15T10:00:00Z",
                        "infoHash": "AABBCCDDEEFF00112233445566778899AABBCCDD",
                        "downloadUrl": format!("http://{addr}/1/download?file=Example.Series.S01.torrent"),
                        "magnetUrl": "magnet:?xt=urn:btih:aabbccddeeff00112233445566778899aabbccdd",
                        "seeders": 42,
                        "leechers": 4,
                        "grabs": 120
                    }
                ])
            } else {
                json!([
                    {
                        "guid": "prowlarr-tor-1",
                        "title": "Example.Series.S01E05.1080p.WEB-DL.x265-GRP",
                        "protocol": "torrent",
                        "indexer": "ExampleTorrentIndexer",
                        "indexerId": 1,
                        "size": 1500000000_i64,
                        "publishDate": "2025-02-14T18:30:00Z",
                        "infoHash": "0123456789ABCDEF0123456789ABCDEF01234567",
                        "downloadUrl": format!("http://{addr}/1/download?file=Example.Series.S01E05.torrent"),
                        "magnetUrl": "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
                        "seeders": 85,
                        "leechers": 7,
                        "grabs": 310,
                        "categories": [{"id": 5000, "name": "TV"}]
                    },
                    {
                        "guid": "prowlarr-nzb-1",
                        "title": "Example.Series.S01E05.2160p.WEB-DL.HDR-GRP",
                        "protocol": "usenet",
                        "indexer": "ExampleUsenetIndexer",
                        "indexerId": 2,
                        "size": 4200000000_i64,
                        "publishDate": "2025-02-14T19:00:00Z",
                        "downloadUrl": format!("http://{addr}/2/download?file=Example.Series.S01E05.nzb"),
                        "grabs": 64,
                        "files": 18,
                        "categories": [{"id": 5040, "name": "TV/HD"}]
                    }
                ])
            };
            MockResponse {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                extra_headers: Vec::new(),
                body: payload.to_string().into_bytes(),
            }
        }
        "/1/download" => MockResponse {
            status: 200,
            reason: "OK",
            content_type: "application/x-bittorrent",
            extra_headers: vec![(
                "Content-Disposition".into(),
                "attachment; filename=\"Example.Series.S01E05.torrent\"".into(),
            )],
            body: b"d8:announce26:http://tracker.example/ann4:infod4:name11:example.mkvee".to_vec(),
        },
        "/2/download" => MockResponse {
            status: 200,
            reason: "OK",
            content_type: "application/x-nzb",
            extra_headers: vec![(
                "Content-Disposition".into(),
                "attachment; filename=\"Example.Series.S01E05.nzb\"".into(),
            )],
            body: br#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"></nzb>"#.to_vec(),
        },
        _ => MockResponse {
            status: 404,
            reason: "Not Found",
            content_type: "text/plain",
            extra_headers: Vec::new(),
            body: b"not found".to_vec(),
        },
    }
}

type MemTransport = ServiceTransport<ConnectRpcService<suyori_contracts::connectrpc::Router>>;

fn in_memory_clients(
    config: ProwlarrConfig,
) -> (
    PluginServiceClient<MemTransport>,
    IndexerPluginServiceClient<MemTransport>,
) {
    let router = build_router(config);
    let transport = ServiceTransport::new(ConnectRpcService::new(router));
    let base_uri: Uri = "http://localhost".parse().expect("valid synthetic URI");
    let client_cfg = ClientConfig::new(base_uri).with_protocol(Protocol::Connect);
    (
        PluginServiceClient::new(transport.clone(), client_cfg.clone()),
        IndexerPluginServiceClient::new(transport, client_cfg),
    )
}

#[tokio::test]
async fn plugin_conformance_and_manifest_pass() {
    let server = MockProwlarrServer::start("[]".into()).await;
    let dir = std::env::temp_dir().join(format!("suyori-prowlarr-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let secret_path = dir.join("api-key");
    std::fs::write(&secret_path, format!("{TEST_API_KEY}\n")).expect("write key");

    let cfg = ProwlarrConfig::from_secret_file(
        server.base_url(),
        &format!("file://{}", secret_path.display()),
    )
    .expect("load config from secret file");

    assert_plugin_conformance(build_router(cfg.clone()))
        .await
        .expect("conformance should pass");

    let (plugin_client, _) = in_memory_clients(cfg);
    let manifest = plugin_client
        .get_manifest(GetManifestRequest::default())
        .await
        .expect("GetManifest")
        .into_view()
        .to_owned_message()
        .manifest
        .into_option()
        .expect("manifest present");

    assert_eq!(manifest.id, "indexer_prowlarr");
    assert_eq!(manifest.license_spdx, "AGPL-3.0-or-later");
    assert_eq!(
        manifest.categories,
        vec![EnumValue::from(PluginCategory::PLUGIN_CATEGORY_INDEXER)]
    );
    assert_eq!(
        manifest.supported_domains,
        vec![
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
        ]
    );
    assert_eq!(manifest.egress_hosts_hint, vec![server.addr.to_string()]);

    let health = plugin_client
        .health_check(HealthCheckRequest::default())
        .await
        .expect("HealthCheck")
        .into_view()
        .to_owned_message();
    assert_eq!(
        health.state,
        EnumValue::from(HealthState::HEALTH_STATE_HEALTHY)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn health_check_reports_degraded_and_unauthorized_states() {
    let degraded_server = MockProwlarrServer::start(
        json!([{"source":"IndexerStatusCheck","type":"warning","message":"One indexer throttled"}])
            .to_string(),
    )
    .await;
    let (plugin_client, _) = in_memory_clients(ProwlarrConfig::new(
        degraded_server.base_url(),
        SecretString::new(TEST_API_KEY),
    ));
    let health = plugin_client
        .health_check(HealthCheckRequest::default())
        .await
        .expect("HealthCheck degraded")
        .into_view()
        .to_owned_message();
    assert_eq!(
        health.state,
        EnumValue::from(HealthState::HEALTH_STATE_DEGRADED)
    );

    let (unauth_client, _) = in_memory_clients(ProwlarrConfig::new(
        degraded_server.base_url(),
        SecretString::new("wrong-key"),
    ));
    let unauth_health = unauth_client
        .health_check(HealthCheckRequest::default())
        .await
        .expect("HealthCheck unauth")
        .into_view()
        .to_owned_message();
    assert_eq!(
        unauth_health.state,
        EnumValue::from(HealthState::HEALTH_STATE_UNHEALTHY)
    );
}

#[tokio::test]
async fn search_by_ids_and_fetch_release_payload_handle_torrent_and_nzb() {
    let server = MockProwlarrServer::start("[]".into()).await;
    let (_, indexer_client) = in_memory_clients(
        ProwlarrConfig::new(server.base_url(), SecretString::new(TEST_API_KEY))
            .with_indexer_ids(vec![1, 2]),
    );

    // 1. Capabilities
    let caps = indexer_client
        .get_indexer_capabilities(GetIndexerCapabilitiesRequest::default())
        .await
        .expect("GetIndexerCapabilities")
        .into_view()
        .to_owned_message()
        .capabilities
        .into_option()
        .expect("capabilities");
    assert_eq!(
        caps.supported_protocols,
        vec![
            EnumValue::from(ReleaseProtocol::RELEASE_PROTOCOL_BITTORRENT),
            EnumValue::from(ReleaseProtocol::RELEASE_PROTOCOL_USENET_NZB),
        ]
    );
    assert_eq!(caps.supported_id_providers, vec!["imdb", "tmdb", "tvdb"]);
    assert!(caps.supports_episode_filter);
    assert!(caps.supports_season_packs);

    // 2. ID-first search returning both torrent & usenet NZB plus season pack
    let search_resp = indexer_client
        .search_by_ids(SearchByIdsRequest {
            media: MessageField::some(CanonicalRef {
                canonical_id: "0194f000-0000-7000-8000-000000000001".into(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
                external_ids: vec![
                    ExternalId {
                        provider: "imdb".into(),
                        value: "tt0903747".into(),
                        confidence: 1.0,
                        ..Default::default()
                    },
                    ExternalId {
                        provider: "tmdb".into(),
                        value: "1396".into(),
                        confidence: 1.0,
                        ..Default::default()
                    },
                    ExternalId {
                        provider: "tvdb".into(),
                        value: "81189".into(),
                        confidence: 1.0,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }),
            episode: MessageField::some(EpisodeRef {
                canonical_episode_id: "0194f000-0000-7000-8000-000000000005".into(),
                canonical_media_id: "0194f000-0000-7000-8000-000000000001".into(),
                season_number: Some(1),
                episode_number: 5,
                ..Default::default()
            }),
            include_season_packs: true,
            max_results: 10,
            ..Default::default()
        })
        .await
        .expect("SearchByIds")
        .into_view()
        .to_owned_message();

    assert_eq!(search_resp.candidates.len(), 3);

    let torrent = &search_resp.candidates[0];
    assert_eq!(torrent.candidate_id, "prowlarr-tor-1");
    assert_eq!(
        torrent.protocol,
        EnumValue::from(ReleaseProtocol::RELEASE_PROTOCOL_BITTORRENT)
    );
    assert_eq!(torrent.indexer_name, "ExampleTorrentIndexer");
    assert_eq!(torrent.size_bytes, 1_500_000_000);
    assert_eq!(
        torrent.info_hash,
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(torrent.seeders, Some(85));
    assert_eq!(torrent.leechers, Some(7));
    assert_eq!(torrent.grabs, Some(310));
    assert!(torrent.published_at.is_set());

    let nzb = &search_resp.candidates[1];
    assert_eq!(nzb.candidate_id, "prowlarr-nzb-1");
    assert_eq!(
        nzb.protocol,
        EnumValue::from(ReleaseProtocol::RELEASE_PROTOCOL_USENET_NZB)
    );
    assert_eq!(nzb.indexer_name, "ExampleUsenetIndexer");
    assert_eq!(nzb.size_bytes, 4_200_000_000);
    assert_eq!(nzb.grabs, Some(64));
    assert!(nzb.published_at.is_set());

    let pack = &search_resp.candidates[2];
    assert_eq!(pack.candidate_id, "prowlarr-pack-1");

    // Verify outbound HTTP queries carried ID-first tokens and X-Api-Key
    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(
        recorded[0].headers.get("x-api-key").map(String::as_str),
        Some(TEST_API_KEY)
    );
    assert!(recorded[0].target.contains("type=tvsearch"));
    assert!(recorded[0].target.contains("ImdbId"));
    assert!(recorded[0].target.contains("TmdbId"));
    assert!(recorded[0].target.contains("TvdbId"));
    assert!(recorded[0].target.contains("Season"));
    assert!(recorded[0].target.contains("Episode"));
    assert!(recorded[0].target.contains("indexerIds=1"));
    assert!(recorded[0].target.contains("indexerIds=2"));

    // 3. FetchReleasePayload for .torrent and .nzb
    let tor_payload = indexer_client
        .fetch_release_payload(FetchReleasePayloadRequest {
            candidate_id: torrent.candidate_id.clone(),
            payload_uri: torrent.payload_uri.clone(),
            ..Default::default()
        })
        .await
        .expect("fetch torrent payload")
        .into_view()
        .to_owned_message();
    assert_eq!(tor_payload.content_type, "application/x-bittorrent");
    assert_eq!(tor_payload.filename, "Example.Series.S01E05.torrent");
    assert!(tor_payload.payload.starts_with(b"d8:announce"));

    let nzb_payload = indexer_client
        .fetch_release_payload(FetchReleasePayloadRequest {
            candidate_id: nzb.candidate_id.clone(),
            payload_uri: nzb.payload_uri.clone(),
            ..Default::default()
        })
        .await
        .expect("fetch nzb payload")
        .into_view()
        .to_owned_message();
    assert_eq!(nzb_payload.content_type, "application/x-nzb");
    assert_eq!(nzb_payload.filename, "Example.Series.S01E05.nzb");
    assert!(nzb_payload.payload.starts_with(b"<?xml"));

    // 4. Reject cross-origin and magnet URIs
    let cross_origin_err = indexer_client
        .fetch_release_payload(FetchReleasePayloadRequest {
            candidate_id: "cross-origin".into(),
            payload_uri: "http://evil.example.invalid/1/download".into(),
            ..Default::default()
        })
        .await
        .expect_err("cross-origin URI must be rejected");
    assert_eq!(cross_origin_err.code, ErrorCode::PermissionDenied);

    let magnet_err = indexer_client
        .fetch_release_payload(FetchReleasePayloadRequest {
            candidate_id: "magnet".into(),
            payload_uri: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into(),
            ..Default::default()
        })
        .await
        .expect_err("magnet URI must be rejected");
    assert_eq!(magnet_err.code, ErrorCode::InvalidArgument);

    // 5. Reject search without supported external IDs
    let no_ids_err = indexer_client
        .search_by_ids(SearchByIdsRequest {
            media: MessageField::some(CanonicalRef {
                canonical_id: "0194f000-0000-7000-8000-000000000099".into(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
                external_ids: vec![],
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect_err("search without IDs must fail");
    assert_eq!(no_ids_err.code, ErrorCode::InvalidArgument);
}

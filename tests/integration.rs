//! Integration and contract conformance tests for the Prowlarr plugin.

mod support;
use http::Uri;
use serde_json::json;
use support::{MockProwlarrServer, TEST_API_KEY};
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
    assert_eq!(
        caps.supported_id_providers,
        vec!["imdb", "tmdb", "tvdb", "anidb", "mal", "anilist"]
    );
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
                episode_number: Some(5),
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

    // 4. Reject direct cross-origin URIs and malformed magnets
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
            payload_uri: "magnet:?xt=urn:btih:invalid".into(),
            ..Default::default()
        })
        .await
        .expect_err("invalid magnet URI must be rejected");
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

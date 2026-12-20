# Suyori Prowlarr Indexer Plugin

This pre-alpha [Suyori](https://github.com/suyori-project) plugin searches a self-hosted Prowlarr instance and retrieves torrent or NZB files on demand. It exposes `PluginService` and `IndexerPluginService` over ConnectRPC and is licensed under `AGPL-3.0-or-later`.

Prowlarr searches use IMDb, TMDB or TVDB IDs. For an anime entry with only AniDB, AniList or MyAnimeList IDs, Core must supply the canonical title. The plugin checks the title and requested episode or season against each returned release. Authentication failures and upstream limits never trigger a broader search. Requests default to 100 releases, with a maximum of 1,000 across up to ten pages per search.

The plugin removes the API key from download links and supplies it only to Prowlarr in an HTTP header. It follows redirects to same-origin `.torrent` and `.nzb` files without forwarding the API key or query parameters. File redirects cannot return to an authenticated endpoint. If Prowlarr redirects to a magnet, the plugin returns the validated torrent topic as a single `text/uri-list` entry. For an external redirect, it uses the exact topic from the original release when available. Other external downloads are rejected. HTTP 429 pauses requests for the upstream `Retry-After` interval, or 60 seconds when it is absent or invalid.

## Configuration

| Environment variable | Required | Default | Description |
| --- | --- | --- | --- |
| `SUYORI_LISTEN_ADDR` | No | `0.0.0.0:8081` | TCP listen address for ConnectRPC/gRPC traffic |
| `PROWLARR_BASE_URL` | Yes | — | Base HTTP/HTTPS URL of the Prowlarr server |
| `PROWLARR_API_KEY_FILE` | Yes | — | `file://` URI of a mounted file containing the Prowlarr API key |
| `PROWLARR_TIMEOUT_MS` | No | `15000` | Upstream HTTP request timeout in milliseconds |
| `PROWLARR_INDEXER_IDS` | No | — | Optional comma-separated Prowlarr indexer IDs to restrict searches |
| `PROWLARR_MAX_PAYLOAD_BYTES` | No | `16777216` | Maximum downloadable `.torrent`/`.nzb` payload size in bytes |

## Links

- Operator setup and configuration guides: [`suyori-project/docs`](https://github.com/suyori-project/docs)
- Protobuf and ConnectRPC v1 contracts: [`suyori-project/contracts`](https://github.com/suyori-project/contracts)

## Building and Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo deny check
./tests/container.sh
```

The container check uses Docker or `CONTAINER_RUNTIME=podman`. It exercises the production image with a [captured response](tests/fixtures/README.md), checks recovery from upstream failures and repeats the wire checks after restart.

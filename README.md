# Suyori Prowlarr Indexer Plugin

> **Status:** Pre-alpha plugin — paused pending Milestone 1. Verified against loopback mocks only; cross-origin/magnet download redirects, anime IDs, and HTTP 429 backoff are tracked for post-Milestone 1. See [issue #1](https://github.com/suyori-project/plugin-indexer-prowlarr/issues/1) and the [Suyori Roadmap](https://github.com/orgs/suyori-project/projects/1).

Generic Prowlarr v1 REST indexer plugin for [Suyori](https://github.com/suyori-project), licensed under `AGPL-3.0-or-later`.

`suyori-plugin-indexer-prowlarr` translates Suyori's `PluginService` and `IndexerPluginService` ConnectRPC contracts into ID-first queries against a self-hosted Prowlarr instance (`/api/v1/health` and `/api/v1/search`) and fetches same-origin `.torrent` or `.nzb` release payloads on demand.

## Configuration

| Environment variable | Required | Default | Description |
| --- | --- | --- | --- |
| `SUYORI_LISTEN_ADDR` | No | `0.0.0.0:8081` | TCP listen address for ConnectRPC/gRPC traffic |
| `PROWLARR_BASE_URL` | Yes | — | Base HTTP/HTTPS URL of the Prowlarr server |
| `PROWLARR_API_KEY_FILE` | Yes | — | `file://` URI or local path containing the Prowlarr API key |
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
```

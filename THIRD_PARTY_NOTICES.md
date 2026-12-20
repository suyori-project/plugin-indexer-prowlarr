# Third-Party Notices

`suyori-project/plugin-indexer-prowlarr` is licensed under `AGPL-3.0-or-later`.

Key upstream dependencies (audited via `deny.toml` and `cargo-deny` in CI):
- `suyori-contracts`, `suyori-plugin-sdk` (`MIT OR Apache-2.0`) — Suyori ConnectRPC v1 contracts and plugin runtime helpers
- `reqwest`, `url` (`MIT OR Apache-2.0`) — Async HTTP client using `rustls` and WHATWG URL parsing
- `tokio`, `tracing`, `tracing-subscriber` (`MIT`) — Async runtime and structured JSON diagnostics
- `serde`, `serde_json`, `thiserror`, `time`, `httpdate` (`MIT OR Apache-2.0`) — Serialization, error definitions and parsing of RFC 3339 and HTTP dates
- `roxmltree` (`MIT OR Apache-2.0`) — Parse NZB release metadata
- `data-encoding` (`MIT`) — Base32 and hexadecimal decoding of torrent identifiers

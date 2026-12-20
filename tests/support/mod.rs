use serde_json::json;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

pub(super) const TEST_API_KEY: &str = "test-prowlarr-key";

#[derive(Debug, Clone)]
pub(super) struct RecordedRequest {
    pub(super) method: String,
    pub(super) target: String,
    pub(super) headers: HashMap<String, String>,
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

pub(super) struct MockProwlarrServer {
    pub(super) addr: SocketAddr,
    state: Arc<Mutex<MockProwlarrState>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl MockProwlarrServer {
    pub(super) async fn start(health_body: String) -> Self {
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

    pub(super) fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub(super) fn recorded_requests(&self) -> Vec<RecordedRequest> {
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
            body: br#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="test" date="1764774060" subject="fixture"><groups><group>example.invalid</group></groups><segments><segment bytes="1" number="1">id@example.invalid</segment></segments></file></nzb>"#.to_vec(),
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

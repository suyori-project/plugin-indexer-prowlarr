"""Exercise all six wire endpoints on a separately built production image."""

import base64
import json
import sys
import threading
import time
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import ClassVar
from urllib.parse import parse_qs, urlsplit

KEY = Path("/run/secrets/indexer").read_text().strip()
BASE = "http://127.0.0.1:9696"
GOLDEN = json.loads(
    (Path(__file__).parent / "fixtures/prowlarr-v1-search.json")
    .read_text()
    .replace("http://prowlarr.example.invalid:9696", BASE + "/gateway")
    .replace("REDACTED", KEY)
)[0]
HASH = GOLDEN["infoHash"]
V2 = "1220" + "23" * 32
TORRENT = b"d4:infod4:name7:exampleee"
NZB = b'<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="test" date="1764774060" subject="fixture"><groups><group>example.invalid</group></groups><segments><segment bytes="1" number="1">id@example.invalid</segment></segments></file></nzb>'
SEARCH = {
    "media": {
        "canonicalId": "0194f000-0000-7000-8000-000000000001",
        "domain": "MEDIA_DOMAIN_ANIME",
        "externalIds": [{"provider": "tvdb", "value": "1234", "confidence": 1}],
    },
    "episode": {"episodeNumber": 5, "seasonNumber": 1},
    "searchTitle": "Example Series",
    "maxResults": 5,
}


class Handler(BaseHTTPRequestHandler):
    mode = "ok"
    requests: ClassVar[list] = []
    invalid: ClassVar[list[str]] = []

    def log_message(self, *_):
        pass

    def do_GET(self):
        url = urlsplit(self.path)
        if url.path.startswith("/files/"):
            if (
                url.query
                or self.headers.get("X-Api-Key")
                or self.server.server_port != 9696
            ):
                self.invalid.append("static file received credentials or a query")
                self.reply(401)
            elif url.path == "/files/release.nzb":
                self.reply(200, NZB)
            elif (
                url.path == "/files/release.torrent"
                or url.path == "/files/mismatch.nzb"
            ):
                self.reply(200, TORRENT)
            elif url.path == "/files/return.nzb":
                self.reply(302, Location="/gateway/1/download?link=opaque")
            elif url.path == "/files/empty.nzb":
                self.reply(200, b"<nzb/>")
            elif url.path == "/files/invalid.nzb":
                self.reply(200, b"<html>Login</html>")
            else:
                self.invalid.append("unexpected static path")
                self.reply(404)
            return
        query = parse_qs(url.query)
        self.requests.append((url.path, query))
        if (
            self.headers.get("X-Api-Key") != KEY
            or KEY in self.path
            or any(key.lower() == "apikey" for key in query)
        ):
            self.invalid.append("invalid credential handling")
            self.reply(401)
            return
        if self.mode == "auth":
            self.reply(401)
        elif self.mode == "down":
            self.reply(503)
        elif self.mode == "slow":
            self.reply(429, **{"Retry-After": "1"})
        elif url.path == "/gateway/api/v1/health":
            self.reply(200, b"[]")
        elif url.path == "/gateway/api/v1/search":
            self.search(query)
        elif url.path == "/gateway/1/download":
            self.download(query["link"][0])
        else:
            self.invalid.append("unexpected URL")
            self.reply(404)

    def search(self, query):
        if self.mode == "unrelated":
            rows = [
                {**GOLDEN, "guid": "other", "title": "Example.More.Series.S01E05"},
                {**GOLDEN, "guid": "prefix", "title": "Another.Example.Series.S01E05"},
                {**GOLDEN, "guid": "mismatch", "title": "Example.Series.S01E06"},
                GOLDEN,
            ]
        elif self.mode == "pages":
            offset = int(query["offset"][0])
            rows = [
                {**GOLDEN, "guid": str(n)}
                for n in range(offset, min(offset + 100, 103))
            ]
        elif "Episode" not in query.get("query", [""])[0]:
            rows = [
                GOLDEN,
                {**GOLDEN, "guid": "pack", "title": "Example.Series.S01.1080p"},
            ]
        else:
            rows = [GOLDEN]
        self.reply(200, json.dumps(rows).encode())

    def download(self, link):
        if link == "opaquedownloadUrl":
            self.reply(200, TORRENT)
        elif link == "nzb":
            self.reply(200, NZB)
        elif link == "oversize":
            self.reply(200, b"x" * 1025)
        elif link == "notpayload":
            self.reply(200, b"<html>Login</html>")
        elif link == "absent":
            self.reply(404)
        else:
            locations = {
                "file": "/files/release.nzb?aPiKey=" + KEY + "&token=redacted#extra",
                "bounce": "/files/return.nzb",
                "invalid": "/files/invalid.nzb",
                "other": "/files/release.html",
                "mismatch": "/files/mismatch.nzb",
                "empty": "/files/empty.nzb",
                "torrent": "/files/release.torrent?signature=redacted",
                "moved": "/1/download?link=opaque",
                "local": "/gateway/1/download?apikey=" + KEY + "&link=nzb",
                "loop": "/gateway/1/download?link=loop",
                "foreign": "http://127.0.0.1:9797/should-never-be-contacted",
                "magnet": f"magnet:?xt=urn:btmh:{V2}&tr=http://example.invalid/{KEY}",
                "bad": "magnet:?xt=invalid",
            }
            self.reply(301, Location=locations[link])

    def reply(self, status, data=b"", **headers):
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        for k, value in headers.items():
            self.send_header(k, value)
        self.end_headers()
        self.wfile.write(data)


def rpc(method, payload=None, error=None):
    service = (
        "PluginService"
        if method in ("HealthCheck", "GetManifest", "ValidateConfig")
        else "IndexerPluginService"
    )
    conn = HTTPConnection("127.0.0.1", 8081, timeout=8)
    try:
        conn.request(
            "POST",
            f"/suyori.plugin.v1.{service}/{method}",
            json.dumps(payload or {}),
            {"Content-Type": "application/json", "Connect-Protocol-Version": "1"},
        )
        response = conn.getresponse()
        data = response.read()
        assert KEY.encode() not in data
        assert all(KEY not in value for _, value in response.getheaders())
        obj = json.loads(data)
        if error:
            assert obj["code"] == error, (method, obj.get("code"))
            if Handler.mode == "slow":
                assert response.status == 429
                assert response.getheader("Retry-After") == "1"
        else:
            assert response.status == 200, (method, response.status, obj.get("code"))
        return obj
    finally:
        conn.close()


def fetch(url, error=None):
    return rpc(
        "FetchReleasePayload", {"candidateId": "release", "payloadUri": url}, error
    )


def startup():
    for _ in range(50):
        try:
            manifest = rpc("GetManifest")["manifest"]
            break
        except ConnectionRefusedError:
            time.sleep(0.1)
    else:
        raise AssertionError("plugin did not start")
    assert manifest["id"] == "indexer_prowlarr"
    assert rpc("HealthCheck")["state"] == "HEALTH_STATE_HEALTHY"
    assert rpc("ValidateConfig")["valid"]
    caps = rpc("GetIndexerCapabilities")["capabilities"]
    assert caps["supportsSeasonPacks"] and "anidb" in caps["supportedIdProviders"]
    results = rpc("SearchByIds", {**SEARCH, "includeSeasonPacks": True})
    direct, pack = results["candidates"]
    assert direct["infoHash"] == HASH and pack["candidateId"] == "pack"
    assert direct["attributes"]["prowlarr.categories"] == "5040,105040"
    assert "apikey" not in json.dumps(results).lower()
    assert Handler.requests[-2][1]["query"] == ["{TvdbId:1234} {Season:1} {Episode:5}"]
    assert Handler.requests[-1][1]["query"] == ["{TvdbId:1234} {Season:1}"]
    payload = fetch(direct["payloadUri"])
    assert payload["contentType"] == "application/x-bittorrent"
    assert base64.b64decode(payload["payload"]) == TORRENT
    print("Manifest, config, health, caps, ID search, pack and torrent passed")


def search_cases():
    Handler.mode = "unrelated"
    for provider in ("anidb", "anilist", "mal"):
        media = {
            **SEARCH["media"],
            "externalIds": [{"provider": provider, "value": "35"}],
        }
        request = {**SEARCH, "media": media}
        results = rpc("SearchByIds", request)
        assert [c["candidateId"] for c in results["candidates"]] == ["release-1"]
        assert Handler.requests[-1][1]["query"] == [
            "Example Series {Season:1} {Episode:5}"
        ]
        rpc("SearchByIds", {**request, "searchTitle": ""}, "failed_precondition")
    Handler.mode = "pages"
    results = rpc("SearchByIds", {**SEARCH, "maxResults": 103})
    assert len(results["candidates"]) == 103
    assert Handler.requests[-1][1]["offset"] == ["100"]
    Handler.mode = "ok"
    print("Anime fallback, unrelated results, page offsets and limits passed")


def downloads():
    url = BASE + "/gateway/1/download?link="
    local = fetch(url + "local")
    assert local["contentType"] == "application/x-nzb"
    assert base64.b64decode(local["payload"]) == NZB
    for link, urn in [
        ("magnet", "urn:btmh:" + V2),
        ("foreign#urn:btih:" + HASH, "urn:btih:" + HASH),
    ]:
        response = fetch(url + link)
        assert response["contentType"] == "text/uri-list"
        assert base64.b64decode(response["payload"]) == f"magnet:?xt={urn}\r\n".encode()
    torrent = fetch(url + "torrent#urn:btih:" + HASH)
    assert base64.b64decode(torrent["payload"]) == TORRENT
    fetch(url + "file#urn:btih:" + HASH, "failed_precondition")
    static = fetch(url + "file")
    assert base64.b64decode(static["payload"]) == NZB
    for link, error in (
        ("bounce", "permission_denied"),
        ("invalid", "unavailable"),
        ("mismatch", "unavailable"),
        ("empty", "unavailable"),
        ("other", "permission_denied"),
        ("moved", "permission_denied"),
        ("foreign", "permission_denied"),
        ("bad", "failed_precondition"),
        ("loop", "failed_precondition"),
        ("absent", "not_found"),
        ("oversize", "resource_exhausted"),
        ("notpayload", "unavailable"),
    ):
        try:
            fetch(url + link, error)
        except (AssertionError, KeyError) as failure:
            raise AssertionError(f"unexpected outcome for {link}") from failure
    print(
        "Same-origin redirect, magnet, external fallback, payload validation and limits passed"
    )

    print(
        "Proxy prefix, credential-free files and redirect back to API blocked as expected"
    )


def failures():
    for mode, error in (("auth", "unauthenticated"), ("down", "unavailable")):
        Handler.mode = mode
        assert rpc("HealthCheck")["state"] == "HEALTH_STATE_UNHEALTHY"
        before = len(Handler.requests)
        rpc("SearchByIds", SEARCH, error)
        assert len(Handler.requests) == before + 1
    Handler.mode = "slow"
    for request in (
        lambda: rpc("SearchByIds", SEARCH, "resource_exhausted"),
        lambda: fetch("/gateway/1/download?link=nzb", "resource_exhausted"),
    ):
        before = len(Handler.requests)
        request()
        request()
        assert len(Handler.requests) == before + 1
        time.sleep(1.1)
    Handler.mode = "ok"
    assert rpc("HealthCheck")["state"] == "HEALTH_STATE_HEALTHY"
    assert rpc("SearchByIds", SEARCH)["candidates"][0]["infoHash"] == HASH
    print("Authentication, outage, shared Retry-After backoff and recovery passed")


if __name__ == "__main__":
    for port in (9696, 9797):
        server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
    startup()
    if "--after-restart" in sys.argv:
        print("Service restart and secret reload passed")
    else:
        search_cases()
        downloads()
        failures()
    assert not Handler.invalid

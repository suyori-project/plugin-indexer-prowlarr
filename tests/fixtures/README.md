# Prowlarr v1 fixture

[prowlarr-v1-search.json](prowlarr-v1-search.json) is a response from Prowlarr 3.1.0.5799, captured in a loopback-only network. The built-in Generic Torznab adapter queried a controlled XML feed containing one synthetic episode. No public indexer or personal account was used.

The [search endpoint](https://prowlarr.com/docs/api/) received `type=tvsearch` with IMDb, TMDB, TVDB, season and episode tokens. The feed received discrete ID, season and episode parameters. The same server forwarded AniDB, AniList and MAL tokens as literal search text. The [upstream query parser](https://github.com/Prowlarr/Prowlarr/blob/1c530df355883bc7757f9d52295b54044ff52632/src/NzbDrone.Core/IndexerSearch/NewznabRequest.cs) documents the recognized tokens.

The proxy origin, API key and encrypted link values in both generated URLs have been replaced. The live server accepted header authentication with the query key removed. A download returned a torrent file, and the magnet proxy returned an HTTP 301 redirect. The tests also exercise [BEP 9](https://www.bittorrent.org/beps/bep_0009.html) topic encodings.

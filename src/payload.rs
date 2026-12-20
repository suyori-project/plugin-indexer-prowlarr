use suyori_contracts::connectrpc::ConnectError;
use url::Url;

/// Accept only Bittorrent metainfo or NZB content. Headers alone may also describe
/// HTML login screens or API errors.
pub(super) fn payload_metadata(
    content_disposition: Option<&str>,
    final_url: &Url,
    candidate_id: &str,
    payload: &[u8],
) -> Result<(String, String), ConnectError> {
    let (content_type, default_ext) = if looks_like_nzb(payload) {
        ("application/x-nzb".to_owned(), "nzb")
    } else if payload.starts_with(b"d")
        && payload.ends_with(b"e")
        && payload.windows(6).any(|w| w == b"4:info")
    {
        ("application/x-bittorrent".to_owned(), "torrent")
    } else {
        return Err(ConnectError::unavailable(
            "unrecognized Prowlarr release payload",
        ));
    };
    let filename = content_disposition
        .and_then(parse_content_disposition_filename)
        .or_else(|| {
            final_url
                .query_pairs()
                .find(|(k, _)| k.eq_ignore_ascii_case("file"))
                .map(|(_, v)| sanitize_filename(&v))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            final_url
                .path_segments()
                .and_then(|mut segs| segs.next_back())
                .map(sanitize_filename)
                .filter(|s| s.ends_with(".torrent") || s.ends_with(".nzb"))
        })
        .unwrap_or_else(|| {
            let base = sanitize_filename(candidate_id);
            let stem = if base.is_empty() { "release" } else { &base };
            format!("{stem}.{default_ext}")
        });

    let filename = if filename
        .to_ascii_lowercase()
        .ends_with(&format!(".{default_ext}"))
    {
        filename
    } else {
        format!("{filename}.{default_ext}")
    };
    Ok((content_type, filename))
}

// Some NZBs declare an external DTD. Permit the declaration without a resolver,
// and reject internal subsets before any entities can be processed.
fn looks_like_nzb(payload: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(payload) else {
        return false;
    };
    let options = roxmltree::ParsingOptions {
        allow_dtd: text.split_once("<!DOCTYPE").is_some_and(|(_, rest)| {
            rest.split_once('>').is_some_and(|(declaration, _)| {
                declaration.trim_start().starts_with("nzb ")
                    && !declaration.contains('[')
                    && !rest.contains("<!DOCTYPE")
                    && !text.contains("<!ENTITY")
            })
        }),
        nodes_limit: 500_000,
        ..Default::default()
    };
    let Ok(doc) = roxmltree::Document::parse_with_options(text, options) else {
        return false;
    };
    let root = doc.root_element();
    root.has_tag_name("nzb")
        && root
            .children()
            .filter(|node| node.has_tag_name("file"))
            .flat_map(|file| file.children())
            .filter(|node| node.has_tag_name("segments"))
            .flat_map(|node| node.children())
            .any(|node| {
                node.has_tag_name("segment") && node.text().is_some_and(|v| !v.trim().is_empty())
            })
}

fn parse_content_disposition_filename(header: &str) -> Option<String> {
    for part in header.split(';').skip(1) {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("filename=") {
            let value = trimmed
                .get(9..)
                .unwrap_or_default()
                .trim()
                .trim_matches('"');
            let clean = sanitize_filename(value);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

pub(super) fn sanitize_filename(raw: &str) -> String {
    let last_segment = raw.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    last_segment
        .chars()
        .filter(|c| {
            !c.is_control()
                && *c != '/'
                && *c != '\\'
                && !matches!(c, '?' | '#' | ':' | '"')
                && *c != '\0'
        })
        .take(180)
        .collect()
}

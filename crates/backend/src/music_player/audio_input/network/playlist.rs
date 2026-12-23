//! Resolve radio tune-in lists before opening the media pipeline.
use std::time::Duration;

use configparser::ini::Ini;
use lianyin_share::structs::request::{
    PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage,
};
use url::Url;

const MAX_PLAYLIST_BYTES: usize = 256 * 1024;

pub(super) async fn resolve(url: &str) -> Result<Vec<Url>, PlaybackSourceFailure> {
    let url = Url::parse(url).map_err(|_| failure(PlaybackSourceCause::Unsupported))?;
    let extension = url.path().rsplit_once('.').map(|(_, extension)| extension);
    let pls = extension.is_some_and(|extension| extension.eq_ignore_ascii_case("pls"));
    let m3u = extension.is_some_and(|extension| extension.eq_ignore_ascii_case("m3u"));
    if !pls && !m3u {
        return Ok(vec![url]);
    }

    let mut response = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(http_failure)?
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(http_failure)?;
    let base = response.url().clone();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(http_failure)? {
        if body.len() + chunk.len() > MAX_PLAYLIST_BYTES {
            return Err(failure(PlaybackSourceCause::LimitError));
        }
        body.extend_from_slice(&chunk);
    }
    // A station label may use a legacy charset even though its URLs are ASCII.
    let text = String::from_utf8_lossy(&body);
    let text = text.trim_start_matches('\u{feff}');
    if text.trim_start().starts_with('<') {
        return Err(super::webpage_failure());
    }
    if m3u && text.lines().any(|line| line.starts_with("#EXT-X-")) {
        return Ok(vec![base]);
    }
    let urls = if pls {
        pls_urls(&base, text)
    } else {
        m3u_urls(&base, text)
    };
    if urls.is_empty() {
        return Err(failure(PlaybackSourceCause::Unsupported));
    }
    Ok(urls)
}

fn m3u_urls(base: &Url, text: &str) -> Vec<Url> {
    m3u::Reader::new(text.as_bytes())
        .entries()
        .filter_map(Result::ok)
        .filter_map(|entry| match entry {
            m3u::Entry::Url(url) => Url::parse(url.as_str()).ok().and_then(http_url),
            m3u::Entry::Path(path) => base.join(path.to_str()?).ok().and_then(http_url),
        })
        .collect()
}

fn pls_urls(base: &Url, text: &str) -> Vec<Url> {
    let mut ini = Ini::new();
    let Ok(mut entries) = ini.read(text.to_owned()) else {
        return Vec::new();
    };
    let Some(playlist) = entries.remove("playlist") else {
        return Vec::new();
    };
    let mut urls: Vec<_> = playlist
        .into_iter()
        .filter_map(|(key, value)| {
            let position = key.strip_prefix("file")?.parse::<u32>().ok()?;
            let url = base.join(value.as_deref()?).ok().and_then(http_url)?;
            Some((position, url))
        })
        .collect();
    urls.sort_by_key(|(position, _)| *position);
    urls.into_iter().map(|(_, url)| url).collect()
}

fn http_url(url: Url) -> Option<Url> {
    matches!(url.scheme(), "http" | "https").then_some(url)
}

fn http_failure(error: reqwest::Error) -> PlaybackSourceFailure {
    let cause = if let Some(status) = error.status() {
        PlaybackSourceCause::HttpStatus(status.as_u16())
    } else if error.is_timeout() {
        PlaybackSourceCause::TransportTimeout
    } else if error.is_connect() {
        PlaybackSourceCause::TransportConnection
    } else {
        PlaybackSourceCause::Transport
    };
    failure(cause)
}

fn failure(cause: PlaybackSourceCause) -> PlaybackSourceFailure {
    PlaybackSourceFailure {
        stage: PlaybackSourceStage::Preparation,
        scope: PlaybackSourceScope::InputStream,
        cause,
    }
}

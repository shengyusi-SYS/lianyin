use super::{ExternalEntry, ExternalSourceError, ExternalVersion, base_url, check_status, client};
use lianyin_share::structs::{
    external_source::{ExternalSourceConnection, ExternalSourceScope},
    music::{ArtistCreditMember, CatalogIdentifier, CatalogIdentifierKind, Music},
};
use serde::Deserialize;

mod lyrics;
pub(crate) use lyrics::auxiliary_lyrics;

pub(crate) fn request(
    connection: &ExternalSourceConnection,
    method: &str,
) -> Result<reqwest::RequestBuilder, ExternalSourceError> {
    let url = base_url(connection)?
        .join(&format!("rest/{method}.view"))
        .map_err(|_| ExternalSourceError::InvalidAddress)?;
    let salt = uuid::Uuid::new_v4().simple().to_string();
    let token = format!("{:x}", md5::compute(format!("{}{salt}", connection.password)));
    Ok(client()?.get(url).query(&[
        ("u", connection.username.as_str()),
        ("t", &token),
        ("s", &salt),
        ("v", "1.16.1"),
        ("c", "lianyin"),
        ("f", "json"),
    ]))
}
async fn json(request: reqwest::RequestBuilder) -> Result<serde_json::Value, ExternalSourceError> {
    let response = request
        .timeout(super::REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(super::transport_error)?;
    check_status(response.status())?;
    let bytes = response.bytes().await.map_err(super::transport_error)?;
    decode_response(&bytes)
}

pub(super) fn decode_response(bytes: &[u8]) -> Result<serde_json::Value, ExternalSourceError> {
    let body: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| ExternalSourceError::Protocol)?;
    let result = body.get("subsonic-response").ok_or(ExternalSourceError::Protocol)?;
    if result.get("status").and_then(|v| v.as_str()) != Some("ok") {
        return Err(match result.pointer("/error/code").and_then(|v| v.as_u64()) {
            Some(40 | 41 | 42 | 43 | 44) => ExternalSourceError::Authentication,
            Some(70) => ExternalSourceError::Missing,
            _ => ExternalSourceError::Protocol,
        });
    }
    Ok(result.clone())
}
pub(crate) async fn check(
    connection: &ExternalSourceConnection,
) -> Result<Vec<ExternalSourceScope>, ExternalSourceError> {
    json(request(connection, "ping")?).await?;
    let value = json(request(connection, "getMusicFolders")?).await?;
    let empty = Vec::new();
    let folders = value
        .pointer("/musicFolders/musicFolder")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty);
    let scopes = folders
        .iter()
        .map(|folder| {
            let id = folder.get("id").ok_or(ExternalSourceError::Protocol)?;
            let id = id
                .as_str()
                .map(str::to_owned)
                .or_else(|| id.as_u64().map(|n| n.to_string()))
                .ok_or(ExternalSourceError::Protocol)?;
            let name = lianyin_share::user_text::sanitize_remote_identity_display_name(
                folder
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or(ExternalSourceError::Protocol)?,
            );
            Ok(ExternalSourceScope { id, name })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if connection
        .music_folder_id
        .as_ref()
        .is_some_and(|id| !scopes.iter().any(|s| &s.id == id))
    {
        return Err(ExternalSourceError::InvalidAddress);
    }
    Ok(scopes)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Artist {
    name: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    music_brainz_id: Option<String>,
}
fn artist_member(artist: Artist, root: &str) -> ArtistCreditMember {
    let mut identifiers = Vec::new();
    for (authority, value) in [
        (format!("external:{root}"), artist.id),
        ("musicbrainz".to_owned(), artist.music_brainz_id),
    ] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            identifiers.push(CatalogIdentifier {
                kind: CatalogIdentifierKind::Artist,
                authority,
                value,
            });
        }
    }
    ArtistCreditMember {
        name: artist.name,
        identifiers,
        ..Default::default()
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Song {
    id: String,
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    artist_id: Option<String>,
    #[serde(default)]
    album: String,
    #[serde(default)]
    album_id: Option<String>,
    #[serde(default)]
    display_album_artist: String,
    #[serde(default)]
    display_artist: String,
    #[serde(default)]
    artists: Vec<Artist>,
    #[serde(default)]
    album_artists: Vec<Artist>,
    #[serde(default)]
    music_brainz_id: Option<String>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    duration: u32,
    #[serde(default)]
    track: u32,
    #[serde(default)]
    disc_number: u32,
    #[serde(default)]
    year: u16,
    #[serde(default)]
    genre: String,
    #[serde(default)]
    suffix: String,
    #[serde(default)]
    path: String,
}
#[tracing::instrument(name = "diagnostic_context", skip_all, fields(stage = "navidrome_page", offset))]
pub(crate) async fn page(
    connection: &ExternalSourceConnection,
    root: &str,
    offset: usize,
) -> Result<Vec<ExternalEntry>, ExternalSourceError> {
    let mut req = request(connection, "search3")?.query(&[
        ("query", ""),
        ("artistCount", "0"),
        ("albumCount", "0"),
        ("songCount", "200"),
        ("songOffset", &offset.to_string()),
    ]);
    if let Some(folder) = &connection.music_folder_id {
        req = req.query(&[("musicFolderId", folder)]);
    }
    let value = json(req).await?;
    let search = value
        .get("searchResult3")
        .filter(|value| value.is_object())
        .ok_or(ExternalSourceError::Protocol)?;
    let songs: Vec<Song> = serde_json::from_value(search.get("song").cloned().unwrap_or_else(|| serde_json::json!([])))
        .map_err(|_| ExternalSourceError::Protocol)?;
    if songs.len() > 200 {
        return Err(ExternalSourceError::Protocol);
    }
    Ok(songs
        .into_iter()
        .map(|song| {
            let mut music = Music::default();
            music.meta.title = song.title;
            music.meta.artist = song.artist.clone();
            music.meta.artist_credit.display = if song.display_artist.is_empty() {
                song.artist
            } else {
                song.display_artist
            };
            music.meta.artist_credit.members = song
                .artists
                .into_iter()
                .map(|artist| artist_member(artist, root))
                .collect();
            music.meta.artists = music
                .meta
                .artist_credit
                .members
                .iter()
                .map(|artist| artist.name.clone())
                .collect();
            if music.meta.artist_credit.members.is_empty() {
                // A legacy display string is not a complete member list.
                music.meta.artist_credit.unassigned_identifiers = song
                    .artist_id
                    .into_iter()
                    .map(|value| CatalogIdentifier {
                        kind: CatalogIdentifierKind::Artist,
                        authority: format!("external:{root}"),
                        value,
                    })
                    .collect();
            }
            music.meta.album = song.album;
            music.meta.album_artist = song.display_album_artist;
            music.meta.release.credit.display = music.meta.album_artist.clone();
            music.meta.release.credit.members = song
                .album_artists
                .into_iter()
                .map(|artist| artist_member(artist, root))
                .collect();
            music.meta.release.identifiers = song
                .album_id
                .map(|value| CatalogIdentifier {
                    kind: CatalogIdentifierKind::Release,
                    authority: format!("external:{root}"),
                    value,
                })
                .into_iter()
                .collect();
            if let Some(value) = song.music_brainz_id.filter(|value| !value.is_empty()) {
                // Child.musicBrainzId is a recording ID, never artist/release.
                music.meta.release.identifiers.push(CatalogIdentifier {
                    kind: CatalogIdentifierKind::Recording,
                    authority: "musicbrainz".into(),
                    value,
                });
            }
            music.meta.size = song.size.unwrap_or(0);
            music.meta.duration_ms = song.duration.saturating_mul(1000);
            music.meta.track_number = song.track;
            music.meta.disc_number = song.disc_number;
            music.meta.year = song.year;
            music.meta.genre = song.genre;
            music.meta.file_name = song.path.rsplit('/').next().unwrap_or_default().to_owned();
            music.detail.format = lianyin_media::normalize_audio_format(&song.suffix)
                .unwrap_or(&song.suffix)
                .to_owned();
            ExternalEntry {
                native_id: song.id,
                music,
                version: ExternalVersion {
                    size: song.size,
                    ..Default::default()
                },
            }
        })
        .collect())
}

/// Native track identity restores current auxiliary requests without persisting URLs.
pub(crate) async fn auxiliary_cover(
    connection: &ExternalSourceConnection,
    native: &str,
) -> anyhow::Result<Option<Vec<u8>>> {
    let value = json(request(connection, "getSong")?.query(&[("id", native)])).await?;
    let song = value.get("song").ok_or(ExternalSourceError::Protocol)?;
    if song.get("id").and_then(|v| v.as_str()) != Some(native) {
        return Err(ExternalSourceError::Protocol.into());
    }
    let Some(cover) = song.get("coverArt").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let response = request(connection, "getCoverArt")?
        .timeout(super::REQUEST_TIMEOUT)
        .query(&[("id", cover)])
        .send()
        .await
        .map_err(super::transport_error)?;
    check_status(response.status())?;
    let bytes = response.bytes().await.map_err(super::transport_error)?;
    Ok(Some(lianyin_media::metadata::convert_cover_to_webp(&bytes)?))
}

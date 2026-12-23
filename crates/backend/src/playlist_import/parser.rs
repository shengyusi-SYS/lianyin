use std::{
    fs,
    io::{BufReader, Cursor},
    path::{Path, PathBuf},
};

use lianyin_share::structs::invoke::PlaylistImportFormat;
use m3u::{Entry, Reader, Url};

use crate::playlist_import::{
    HLS_MANIFEST_TAGS, MAX_PLAYLIST_IMPORT_FILE_BYTES, ParsedPlaylist, ParsedPlaylistEntry, ParsedPlaylistEntryKind,
    PlaylistImportError,
};

pub fn parse_playlist_file(path: &Path) -> Result<ParsedPlaylist, PlaylistImportError> {
    let absolute_path = absolute_playlist_path(path);
    let format = detect_format(&absolute_path)?;
    let content = read_playlist_text(&absolute_path)?;

    if format == PlaylistImportFormat::M3u8 && is_hls_manifest(&content) {
        return Err(PlaylistImportError::HlsManifest {
            path: absolute_path.clone(),
        });
    }

    let playlist_dir = absolute_path.parent().unwrap_or_else(|| Path::new("."));
    let entries = parse_entries(&content, playlist_dir, &absolute_path)?;

    Ok(ParsedPlaylist {
        format,
        suggested_name: absolute_path.file_stem().map(|stem| stem.to_string_lossy().to_string()),
        entries,
    })
}

fn absolute_playlist_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }

    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn detect_format(path: &Path) -> Result<PlaylistImportFormat, PlaylistImportError> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    match ext.as_deref() {
        Some("m3u") => Ok(PlaylistImportFormat::M3u),
        Some("m3u8") => Ok(PlaylistImportFormat::M3u8),
        _ => Err(PlaylistImportError::UnsupportedFormat {
            path: path.to_path_buf(),
        }),
    }
}

fn read_playlist_text(path: &Path) -> Result<String, PlaylistImportError> {
    let metadata = fs::metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PlaylistImportError::FileMissing {
                path: path.to_path_buf(),
            }
        } else {
            PlaylistImportError::ParseFailed {
                path: path.to_path_buf(),
                reason: format!("failed to read metadata: {error}"),
            }
        }
    })?;

    if metadata.len() > MAX_PLAYLIST_IMPORT_FILE_BYTES {
        return Err(PlaylistImportError::TooLarge {
            path: path.to_path_buf(),
            size: metadata.len(),
            max_bytes: MAX_PLAYLIST_IMPORT_FILE_BYTES,
        });
    }

    let bytes = fs::read(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PlaylistImportError::FileMissing {
                path: path.to_path_buf(),
            }
        } else {
            PlaylistImportError::ParseFailed {
                path: path.to_path_buf(),
                reason: format!("failed to read file: {error}"),
            }
        }
    })?;

    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes.as_slice());
    String::from_utf8(bytes.to_vec()).map_err(|error| PlaylistImportError::ParseFailed {
        path: path.to_path_buf(),
        reason: format!("playlist is not valid UTF-8: {error}"),
    })
}

fn is_hls_manifest(content: &str) -> bool {
    content
        .lines()
        .map(str::trim_start)
        .any(|line| line.starts_with("#EXT-X-") || HLS_MANIFEST_TAGS.iter().any(|tag| line.starts_with(tag)))
}

fn parse_entries(
    content: &str,
    playlist_dir: &Path,
    playlist_path: &Path,
) -> Result<Vec<ParsedPlaylistEntry>, PlaylistImportError> {
    let mut entries = Vec::new();
    let mut pending_extinf = None;

    for raw_line in content.lines() {
        let control_line = raw_line.trim_start().trim_end();
        if control_line.is_empty() {
            continue;
        }

        if control_line.starts_with("#EXTINF:") {
            pending_extinf = parse_extinf_display_hint(control_line);
            continue;
        }

        if control_line.starts_with('#') {
            continue;
        }

        let entry = parse_m3u_entry_line(control_line, playlist_path)?;
        let mut parsed = parsed_entry_from_m3u(entry, playlist_dir);
        parsed.raw_location = raw_line.to_string();
        parsed.raw_is_single_component = is_single_component_playlist_text(raw_line);
        parsed.display_hint = pending_extinf.take().or(parsed.display_hint);
        entries.push(parsed);
    }

    Ok(entries)
}

fn parse_m3u_entry_line(line: &str, playlist_path: &Path) -> Result<Entry, PlaylistImportError> {
    let cursor = Cursor::new(format!("{line}\n"));
    let mut reader = Reader::new(BufReader::new(cursor));
    reader
        .entries()
        .next()
        .transpose()
        .map_err(|error| PlaylistImportError::ParseFailed {
            path: playlist_path.to_path_buf(),
            reason: error.to_string(),
        })?
        .ok_or_else(|| PlaylistImportError::ParseFailed {
            path: playlist_path.to_path_buf(),
            reason: "playlist entry is empty".to_string(),
        })
}

fn parse_extinf_display_hint(line: &str) -> Option<String> {
    line.split_once(',')
        .map(|(_, name)| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

fn parsed_entry_from_m3u(entry: Entry, playlist_dir: &Path) -> ParsedPlaylistEntry {
    match entry {
        Entry::Path(path) => parsed_entry_from_path(path, playlist_dir),
        Entry::Url(url) => parsed_entry_from_url(url),
    }
}

fn parsed_entry_from_path(path: PathBuf, playlist_dir: &Path) -> ParsedPlaylistEntry {
    let raw_location = path.to_string_lossy().to_string();
    let raw_is_single_component = is_single_component_playlist_text(&raw_location);

    if raw_location.starts_with("file://") {
        return match Url::parse(&raw_location).ok().and_then(|url| url.to_file_path().ok()) {
            Some(local_path) => ParsedPlaylistEntry {
                display_hint: local_path.file_name().map(|name| name.to_string_lossy().to_string()),
                kind: ParsedPlaylistEntryKind::LocalPath(local_path),
                raw_location,
                raw_is_single_component,
            },
            None => ParsedPlaylistEntry {
                raw_location,
                kind: ParsedPlaylistEntryKind::Invalid,
                display_hint: None,
                raw_is_single_component,
            },
        };
    }

    if raw_location.contains("://") {
        if let Ok(url) = Url::parse(&raw_location) {
            return parsed_entry_from_url(url);
        }

        return ParsedPlaylistEntry {
            raw_location,
            kind: ParsedPlaylistEntryKind::Invalid,
            display_hint: None,
            raw_is_single_component,
        };
    }

    let local_path = if path.is_absolute() || is_windows_absolute_path(&raw_location) {
        path
    } else {
        playlist_dir.join(&path)
    };

    ParsedPlaylistEntry {
        display_hint: local_path.file_name().map(|name| name.to_string_lossy().to_string()),
        kind: ParsedPlaylistEntryKind::LocalPath(local_path),
        raw_location,
        raw_is_single_component,
    }
}

fn parsed_entry_from_url(url: Url) -> ParsedPlaylistEntry {
    let raw_location = url.to_string();
    match url.scheme() {
        "file" => match url.to_file_path() {
            Ok(local_path) => ParsedPlaylistEntry {
                display_hint: local_path.file_name().map(|name| name.to_string_lossy().to_string()),
                kind: ParsedPlaylistEntryKind::LocalPath(local_path),
                raw_location,
                raw_is_single_component: false,
            },
            Err(_) => ParsedPlaylistEntry {
                raw_location,
                kind: ParsedPlaylistEntryKind::Invalid,
                display_hint: None,
                raw_is_single_component: false,
            },
        },
        "http" | "https" => ParsedPlaylistEntry {
            display_hint: Some(raw_location.clone()),
            kind: ParsedPlaylistEntryKind::RemoteUrl(raw_location.clone()),
            raw_location,
            raw_is_single_component: false,
        },
        _ => ParsedPlaylistEntry {
            raw_location,
            kind: ParsedPlaylistEntryKind::Invalid,
            display_hint: None,
            raw_is_single_component: false,
        },
    }
}

fn is_single_component_playlist_text(raw: &str) -> bool {
    if raw.is_empty() || raw.contains(['/', '\\']) || has_windows_drive_prefix(raw) {
        return false;
    }

    !has_uri_scheme(raw)
}

fn has_windows_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn has_uri_scheme(raw: &str) -> bool {
    let Some((scheme, _)) = raw.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphabetic())
        && chars.all(|character| character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.'))
}

fn is_windows_absolute_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\')
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn playlist_import_roundtrip_parse_classifies_raw_single_components_conservatively() {
        for raw in ["track.flac", "A title without extension"] {
            assert!(
                is_single_component_playlist_text(raw),
                "expected single component: {raw}"
            );
        }
        for raw in [
            "dir/track.flac",
            "dir\\track.flac",
            "C:\\Music\\track.flac",
            "C:track.flac",
            "https://example.invalid/track.flac",
            "file:///music/track.flac",
        ] {
            assert!(
                !is_single_component_playlist_text(raw),
                "expected structured location: {raw}"
            );
        }

        let dir = TempDir::new().unwrap();
        let playlist_path = dir.path().join("roundtrip.m3u8");
        fs::write(&playlist_path, b"track.flac\ndir/track.flac\n Title \n").unwrap();
        let parsed = parse_playlist_file(&playlist_path).unwrap();
        assert!(parsed.entries[0].raw_is_single_component);
        assert!(!parsed.entries[1].raw_is_single_component);
        assert_eq!(parsed.entries[2].raw_location, " Title ");
        assert!(parsed.entries[2].raw_is_single_component);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lianyin-playlist-import-{name}-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_playlist(name: &str, ext: &str, content: &[u8]) -> (PathBuf, PathBuf) {
        let dir = temp_dir(name);
        let path = dir.join(format!("sample.{ext}"));
        fs::write(&path, content).unwrap();
        (dir, path)
    }

    #[test]
    fn parse_rejects_file_larger_than_8_mib() {
        let (dir, path) = write_playlist(
            "too-large",
            "m3u",
            &vec![b'a'; (MAX_PLAYLIST_IMPORT_FILE_BYTES as usize) + 1],
        );

        let error = parse_playlist_file(&path).unwrap_err();
        assert!(matches!(
            error,
            PlaylistImportError::TooLarge {
                max_bytes: MAX_PLAYLIST_IMPORT_FILE_BYTES,
                ..
            }
        ));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_m3u_keeps_relative_entries_and_duplicates() {
        let (dir, path) = write_playlist(
            "relative-duplicate",
            "m3u",
            br#"#EXTM3U
# comment
tracks/song.mp3
tracks/song.mp3
"#,
        );

        let parsed = parse_playlist_file(&path).unwrap();
        assert_eq!(parsed.format, PlaylistImportFormat::M3u);
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[0].raw_location, "tracks/song.mp3");
        assert_eq!(parsed.entries[1].raw_location, "tracks/song.mp3");

        let expected_path = dir.join("tracks/song.mp3");
        assert_eq!(
            parsed.entries[0].kind,
            ParsedPlaylistEntryKind::LocalPath(expected_path.clone())
        );
        assert_eq!(
            parsed.entries[1].kind,
            ParsedPlaylistEntryKind::LocalPath(expected_path)
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_m3u8_rejects_hls_manifest() {
        let (dir, path) = write_playlist(
            "hls",
            "m3u8",
            br#"#EXTM3U
#EXT-X-TARGETDURATION:6
#EXTINF:6,
segment.ts
"#,
        );

        let error = parse_playlist_file(&path).unwrap_err();
        assert!(matches!(error, PlaylistImportError::HlsManifest { .. }));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_m3u8_rejects_hls_manifest_with_other_ext_x_tags() {
        let (dir, path) = write_playlist(
            "hls-version",
            "m3u8",
            br#"#EXTM3U
#EXT-X-VERSION:3
#EXTINF:6,
segment.ts
"#,
        );

        let error = parse_playlist_file(&path).unwrap_err();
        assert!(matches!(error, PlaylistImportError::HlsManifest { .. }));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_file_uri_decodes_percent_encoding() {
        let dir = temp_dir("file-uri");
        let song_path = dir.join("My Song.mp3");
        fs::write(&song_path, b"song").unwrap();
        let file_url = Url::from_file_path(&song_path).unwrap().to_string();
        let playlist_path = dir.join("sample.m3u");
        fs::write(&playlist_path, format!("{file_url}\n")).unwrap();

        let parsed = parse_playlist_file(&playlist_path).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].kind, ParsedPlaylistEntryKind::LocalPath(song_path));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_windows_absolute_path_as_local_path() {
        let (dir, path) = write_playlist("windows-absolute", "m3u", b"C:/Music/Artist/Song.mp3\n");

        let parsed = parse_playlist_file(&path).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(
            parsed.entries[0].kind,
            ParsedPlaylistEntryKind::LocalPath(PathBuf::from("C:/Music/Artist/Song.mp3"))
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_windows_backslash_path_as_local_path() {
        let (dir, path) = write_playlist("windows-backslash", "m3u", b"C:\\Music\\Artist\\Song.mp3\n");

        let parsed = parse_playlist_file(&path).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(
            parsed.entries[0].kind,
            ParsedPlaylistEntryKind::LocalPath(PathBuf::from("C:\\Music\\Artist\\Song.mp3"))
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_utf8_bom_playlist() {
        let dir = temp_dir("utf8-bom");
        let playlist_path = dir.join("sample.m3u");
        fs::write(&playlist_path, b"\xEF\xBB\xBFtrack.mp3\n").unwrap();

        let parsed = parse_playlist_file(&playlist_path).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].raw_location, "track.mp3");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_extinf_uses_title_as_display_hint() {
        let (dir, path) = write_playlist(
            "extinf-display",
            "m3u",
            br#"#EXTM3U
#EXTINF:123,Artist - Title
tracks/song.mp3
"#,
        );

        let parsed = parse_playlist_file(&path).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].display_hint.as_deref(), Some("Artist - Title"));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parse_relative_playlist_path_resolves_entries_to_absolute_paths() {
        let cwd = std::env::current_dir().unwrap();
        let dir = cwd
            .join("target")
            .join(format!("playlist-import-relative-{}", uuid::Uuid::now_v7()));
        fs::create_dir_all(dir.join("tracks")).unwrap();

        let playlist_path = dir.join("sample.m3u");
        fs::write(&playlist_path, b"tracks/song.mp3\n").unwrap();
        let relative_playlist = playlist_path.strip_prefix(&cwd).unwrap().to_path_buf();

        let parsed = parse_playlist_file(&relative_playlist).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(
            parsed.entries[0].kind,
            ParsedPlaylistEntryKind::LocalPath(dir.join("tracks/song.mp3"))
        );

        fs::remove_dir_all(dir).unwrap();
    }
}

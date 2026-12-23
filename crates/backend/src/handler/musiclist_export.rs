use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use lianyin_share::structs::invoke::{
    ExportMusiclistM3u8ErrorKind, ExportMusiclistM3u8Invoke, ExportMusiclistM3u8Result, ExportMusiclistM3u8Return,
};

use super::Handler;
#[cfg(target_os = "android")]
use super::filesystem::primary_android_shared_storage_root;
use crate::db::{AppDb, MusiclistExportSnapshot};

#[derive(Clone, Debug)]
enum ExportDestinationPolicy {
    #[cfg_attr(
        not(any(test, target_os = "android")),
        expect(dead_code, reason = "Android export policy is also exercised by host tests")
    )]
    Android {
        primary_shared_root: PathBuf,
    },
    Desktop,
}

fn current_export_destination_policy() -> ExportDestinationPolicy {
    #[cfg(target_os = "android")]
    {
        ExportDestinationPolicy::Android {
            primary_shared_root: primary_android_shared_storage_root(),
        }
    }
    #[cfg(not(target_os = "android"))]
    {
        ExportDestinationPolicy::Desktop
    }
}

fn validate_export_destination_request(
    policy: &ExportDestinationPolicy,
    requested: Option<&str>,
) -> Result<(), ExportMusiclistM3u8ErrorKind> {
    match (policy, requested) {
        (ExportDestinationPolicy::Android { .. }, Some(_)) => Err(ExportMusiclistM3u8ErrorKind::DestinationNotAllowed),
        (ExportDestinationPolicy::Desktop, None) => Err(ExportMusiclistM3u8ErrorKind::DestinationRequired),
        _ => Ok(()),
    }
}

fn classify_export_io_failure(
    stage: &'static str,
    error: &std::io::Error,
    kind: ExportMusiclistM3u8ErrorKind,
) -> ExportMusiclistM3u8ErrorKind {
    tracing::warn!(
        event = "musiclist_export_io_failure",
        stage,
        error_kind = ?kind,
        io_error_kind = ?error.kind(),
        os_error_code = ?error.raw_os_error(),
        "Musiclist export filesystem operation failed"
    );
    kind
}

fn resolve_export_directory(
    policy: &ExportDestinationPolicy,
    requested: Option<&str>,
) -> Result<PathBuf, ExportMusiclistM3u8ErrorKind> {
    validate_export_destination_request(policy, requested)?;
    match policy {
        ExportDestinationPolicy::Android { primary_shared_root } => {
            let destination = primary_shared_root.join("Documents").join("lianyin");
            std::fs::create_dir_all(&destination).map_err(|error| {
                classify_export_io_failure(
                    "create_destination_directory",
                    &error,
                    ExportMusiclistM3u8ErrorKind::DestinationUnavailable,
                )
            })?;
            destination
                .is_dir()
                .then_some(destination)
                .ok_or(ExportMusiclistM3u8ErrorKind::DestinationUnavailable)
        }
        ExportDestinationPolicy::Desktop => {
            let destination = PathBuf::from(requested.expect("desktop request was validated"));
            destination
                .is_dir()
                .then_some(destination)
                .ok_or(ExportMusiclistM3u8ErrorKind::DestinationUnavailable)
        }
    }
}

fn sanitize_export_stem(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|character| {
            if character.is_control() || matches!(character, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                character
            }
        })
        .collect();
    let stem = replaced
        .trim_start()
        .trim_end_matches(|character: char| character.is_whitespace() || character == '.');
    if stem.is_empty() || matches!(stem, "." | "..") {
        "playlist".to_string()
    } else {
        stem.to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitStage {
    Write,
    Flush,
    Sync,
    Persist,
}

trait CommitFaultInjector {
    fn check(&self, stage: CommitStage) -> std::io::Result<()>;
}

struct NoCommitFault;

impl CommitFaultInjector for NoCommitFault {
    fn check(&self, _stage: CommitStage) -> std::io::Result<()> {
        Ok(())
    }
}

fn commit_m3u8_noclobber(directory: &Path, stem: &str, bytes: &[u8]) -> Result<PathBuf, ExportMusiclistM3u8ErrorKind> {
    commit_m3u8_noclobber_with_faults(directory, stem, bytes, &NoCommitFault)
}

fn commit_m3u8_for_policy(
    policy: &ExportDestinationPolicy,
    directory: &Path,
    stem: &str,
    bytes: &[u8],
) -> Result<PathBuf, ExportMusiclistM3u8ErrorKind> {
    match policy {
        ExportDestinationPolicy::Android { .. } => {
            commit_m3u8_android_direct_with_faults(directory, stem, bytes, &NoCommitFault)
        }
        ExportDestinationPolicy::Desktop => commit_m3u8_noclobber(directory, stem, bytes),
    }
}

fn is_windows_reserved_device_filename(filename: &str) -> bool {
    let basename = filename
        .split('.')
        .next()
        .unwrap_or(filename)
        .trim_end_matches([' ', '.']);
    if ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|reserved| basename.eq_ignore_ascii_case(reserved))
    {
        return true;
    }

    let bytes = basename.as_bytes();
    bytes.len() == 4
        && (bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT"))
        && matches!(bytes[3], b'1'..=b'9')
}

fn is_portable_export_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= 255
        && filename.encode_utf16().count() <= 255
        && !is_windows_reserved_device_filename(filename)
}

fn export_filename(stem: &str, sequence: u64) -> String {
    if sequence == 1 {
        format!("{stem}.m3u8")
    } else {
        format!("{stem} ({sequence}).m3u8")
    }
}

fn validate_export_stem(stem: &str) -> Result<(), ExportMusiclistM3u8ErrorKind> {
    if Path::new(stem).file_name().and_then(|value| value.to_str()) != Some(stem) || matches!(stem, "" | "." | "..") {
        Err(ExportMusiclistM3u8ErrorKind::SafeFilenameUnavailable)
    } else {
        Ok(())
    }
}

fn commit_m3u8_android_direct_with_faults(
    directory: &Path,
    stem: &str,
    bytes: &[u8],
    faults: &impl CommitFaultInjector,
) -> Result<PathBuf, ExportMusiclistM3u8ErrorKind> {
    validate_export_stem(stem)?;

    for sequence in 1_u64.. {
        let filename = export_filename(stem, sequence);
        if !is_portable_export_filename(&filename) {
            return Err(ExportMusiclistM3u8ErrorKind::SafeFilenameUnavailable);
        }
        let destination = directory.join(filename);
        let mut output = match OpenOptions::new().write(true).create_new(true).open(&destination) {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(classify_export_io_failure(
                    "create_final_file",
                    &error,
                    ExportMusiclistM3u8ErrorKind::FileCommitFailed,
                ));
            }
        };

        let write_result = faults
            .check(CommitStage::Write)
            .and_then(|_| output.write_all(bytes))
            .and_then(|_| faults.check(CommitStage::Flush))
            .and_then(|_| output.flush())
            .and_then(|_| faults.check(CommitStage::Sync))
            .and_then(|_| output.sync_all());
        if let Err(error) = write_result {
            classify_export_io_failure("direct_write", &error, ExportMusiclistM3u8ErrorKind::FileCommitFailed);
            drop(output);
            if let Err(cleanup_error) = std::fs::remove_file(&destination) {
                classify_export_io_failure(
                    "cleanup_incomplete_final_file",
                    &cleanup_error,
                    ExportMusiclistM3u8ErrorKind::FileCommitFailed,
                );
            }
            return Err(ExportMusiclistM3u8ErrorKind::FileCommitFailed);
        }
        return Ok(destination);
    }
    unreachable!("the export suffix sequence is unbounded")
}

fn commit_m3u8_noclobber_with_faults(
    directory: &Path,
    stem: &str,
    bytes: &[u8],
    faults: &impl CommitFaultInjector,
) -> Result<PathBuf, ExportMusiclistM3u8ErrorKind> {
    validate_export_stem(stem)?;

    for sequence in 1_u64.. {
        let filename = export_filename(stem, sequence);
        if !is_portable_export_filename(&filename) {
            return Err(ExportMusiclistM3u8ErrorKind::SafeFilenameUnavailable);
        }
        let destination = directory.join(filename);
        let mut temporary = tempfile::NamedTempFile::new_in(directory).map_err(|error| {
            classify_export_io_failure(
                "create_temporary_file",
                &error,
                ExportMusiclistM3u8ErrorKind::FileCommitFailed,
            )
        })?;
        faults
            .check(CommitStage::Write)
            .and_then(|_| temporary.write_all(bytes))
            .map_err(|error| {
                classify_export_io_failure("write", &error, ExportMusiclistM3u8ErrorKind::FileCommitFailed)
            })?;
        faults
            .check(CommitStage::Flush)
            .and_then(|_| temporary.flush())
            .map_err(|error| {
                classify_export_io_failure("flush", &error, ExportMusiclistM3u8ErrorKind::FileCommitFailed)
            })?;
        faults
            .check(CommitStage::Sync)
            .and_then(|_| temporary.as_file().sync_all())
            .map_err(|error| {
                classify_export_io_failure("sync", &error, ExportMusiclistM3u8ErrorKind::FileCommitFailed)
            })?;
        faults.check(CommitStage::Persist).map_err(|error| {
            classify_export_io_failure(
                "persist_preflight",
                &error,
                ExportMusiclistM3u8ErrorKind::FileCommitFailed,
            )
        })?;
        match temporary.persist_noclobber(&destination) {
            Ok(_) => return Ok(destination),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(classify_export_io_failure(
                    "persist_noclobber",
                    &error.error,
                    ExportMusiclistM3u8ErrorKind::FileCommitFailed,
                ));
            }
        }
    }
    unreachable!("the export suffix sequence is unbounded")
}

async fn export_musiclist_m3u8_with_policy(
    db: &AppDb,
    params: ExportMusiclistM3u8Invoke,
    policy: &ExportDestinationPolicy,
) -> anyhow::Result<ExportMusiclistM3u8Return> {
    if let Err(kind) = validate_export_destination_request(policy, params.destination_directory.as_deref()) {
        return Ok(ExportMusiclistM3u8Return::Failure(kind));
    }
    let Some(snapshot) = db.get_musiclist_export_snapshot(&params.musiclist_id)? else {
        return Ok(ExportMusiclistM3u8Return::Failure(
            ExportMusiclistM3u8ErrorKind::MusiclistNotExportable,
        ));
    };
    let projection = project_m3u8(&snapshot);
    let directory = match resolve_export_directory(policy, params.destination_directory.as_deref()) {
        Ok(directory) => directory,
        Err(kind) => return Ok(ExportMusiclistM3u8Return::Failure(kind)),
    };
    let stem = sanitize_export_stem(&snapshot.musiclist_name);
    let output_path = match commit_m3u8_for_policy(policy, &directory, &stem, &projection.bytes) {
        Ok(path) => path,
        Err(kind) => return Ok(ExportMusiclistM3u8Return::Failure(kind)),
    };
    Ok(ExportMusiclistM3u8Return::Success(ExportMusiclistM3u8Result {
        output_path: output_path.to_string_lossy().into_owned(),
        total_entries: projection.total_entries,
        written_entries: projection.written_entries,
        filename_entries: projection.filename_entries,
        title_fallback_entries: projection.title_fallback_entries,
        excluded_entries: projection.excluded_entries,
    }))
}

impl Handler {
    pub async fn export_musiclist_m3u8(
        &self,
        params: ExportMusiclistM3u8Invoke,
    ) -> anyhow::Result<ExportMusiclistM3u8Return> {
        export_musiclist_m3u8_with_policy(&self.db, params, &current_export_destination_policy()).await
    }
}

struct M3u8Projection {
    bytes: Vec<u8>,
    total_entries: u32,
    written_entries: u32,
    filename_entries: u32,
    title_fallback_entries: u32,
    excluded_entries: u32,
}

fn extract_m3u_leaf_filename(path: &str) -> Option<&str> {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.last().is_some_and(|byte| matches!(byte, b'/' | b'\\')) {
        return None;
    }

    let is_unc = bytes.len() >= 2 && matches!(bytes[0], b'/' | b'\\') && matches!(bytes[1], b'/' | b'\\');
    let candidate = if is_unc {
        let mut components = path[2..].split(['/', '\\']).filter(|component| !component.is_empty());
        components.next()?;
        components.next()?;
        components.next().into_iter().chain(components).last()?
    } else if path.contains(['/', '\\']) {
        path.rsplit(['/', '\\']).next()?
    } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &path[2..]
    } else {
        path
    };

    (!candidate.is_empty() && candidate != "." && candidate != "..").then_some(candidate)
}

fn is_m3u_safe_candidate(value: &str) -> bool {
    let Some(first) = value.chars().next() else {
        return false;
    };
    let last = value
        .chars()
        .next_back()
        .expect("a non-empty string has a last character");

    first != '#' && !first.is_whitespace() && !last.is_whitespace() && !value.chars().any(char::is_control)
}

fn project_m3u8(snapshot: &MusiclistExportSnapshot) -> M3u8Projection {
    let mut projection = M3u8Projection {
        bytes: b"#EXTM3U\n".to_vec(),
        total_entries: 0,
        written_entries: 0,
        filename_entries: 0,
        title_fallback_entries: 0,
        excluded_entries: 0,
    };

    for entry in &snapshot.entries {
        projection.total_entries = projection
            .total_entries
            .checked_add(1)
            .expect("export snapshot entry count must fit u32");

        if entry.local_path.is_none() && entry.title.is_none() {
            projection.excluded_entries += 1;
            continue;
        }

        let filename = entry
            .local_path
            .as_deref()
            .and_then(extract_m3u_leaf_filename)
            .filter(|candidate| is_m3u_safe_candidate(candidate));
        if let Some(filename) = filename {
            projection.bytes.extend_from_slice(filename.as_bytes());
            projection.bytes.push(b'\n');
            projection.written_entries += 1;
            projection.filename_entries += 1;
            continue;
        }

        let title = entry
            .title
            .as_deref()
            .filter(|candidate| is_m3u_safe_candidate(candidate));
        if let Some(title) = title {
            projection.bytes.extend_from_slice(title.as_bytes());
            projection.bytes.push(b'\n');
            projection.written_entries += 1;
            projection.title_fallback_entries += 1;
        } else {
            projection.excluded_entries += 1;
        }
    }

    assert_eq!(
        projection.total_entries,
        projection.written_entries + projection.excluded_entries
    );
    assert_eq!(
        projection.written_entries,
        projection.filename_entries + projection.title_fallback_entries
    );
    projection
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc, thread};

    use lianyin_share::structs::{
        music::{Music, MusicListEntryId},
        music_list::{ListKind, MusicList, SourceType},
    };

    use super::*;
    use crate::db::MusiclistExportEntry;
    use crate::playlist_import::{PlaylistImportCandidate, matcher::match_playlist, parser::parse_playlist_file};

    struct FailAt(CommitStage);

    impl CommitFaultInjector for FailAt {
        fn check(&self, stage: CommitStage) -> std::io::Result<()> {
            if stage == self.0 {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected commit failure",
                ))
            } else {
                Ok(())
            }
        }
    }

    fn entry_id(value: u128) -> MusicListEntryId {
        uuid::Uuid::from_u128(value).into()
    }

    fn entry(id: u128, sort_order: i64, local_path: Option<&str>, title: Option<&str>) -> MusiclistExportEntry {
        MusiclistExportEntry {
            entry_id: entry_id(id),
            sort_order,
            local_path: local_path.map(str::to_string),
            title: title.map(str::to_string),
        }
    }

    fn snapshot(entries: Vec<MusiclistExportEntry>) -> MusiclistExportSnapshot {
        MusiclistExportSnapshot {
            musiclist_id: "projection-list".to_string(),
            musiclist_name: "Projection list".to_string(),
            entries,
        }
    }

    #[test]
    fn musiclist_m3u8_projection_extracts_cross_platform_leaf_filenames() {
        let cases = [
            ("/music/album/track.flac", Some("track.flac")),
            ("C:\\Music\\Album\\track.flac", Some("track.flac")),
            ("\\\\server\\share\\album\\track.flac", Some("track.flac")),
            ("\\\\server\\share\\track.flac", Some("track.flac")),
            ("C:track.flac", Some("track.flac")),
            ("track.flac", Some("track.flac")),
            ("1:track.flac", Some("1:track.flac")),
            ("/music/album/", None),
            ("C:\\Music\\Album\\", None),
            ("/", None),
            ("\\", None),
            ("C:\\", None),
            ("C:", None),
            (".", None),
            ("..", None),
            ("", None),
            ("\\\\server", None),
            ("\\\\server\\share", None),
            ("\\\\server\\share\\", None),
        ];

        for (path, expected) in cases {
            assert_eq!(
                extract_m3u_leaf_filename(path),
                expected,
                "unexpected leaf extraction for {path:?}"
            );
        }
    }

    #[test]
    fn musiclist_m3u8_projection_rejects_line_unsafe_candidates() {
        let safe = [
            "track.flac",
            "two words.flac",
            "歌曲🎵.flac",
            "title/with\\punctuation:ok",
        ];
        for value in safe {
            assert!(is_m3u_safe_candidate(value), "expected safe candidate: {value:?}");
        }

        let unsafe_values = [
            "",
            "line\rbreak",
            "line\nbreak",
            "tab\tinside",
            "nul\0inside",
            "next\u{0085}line",
            "\u{2003}leading",
            "trailing\u{00a0}",
            " \u{2003}",
            "#comment",
            "#EXT-X-VERSION:3",
        ];
        for value in unsafe_values {
            assert!(!is_m3u_safe_candidate(value), "expected unsafe candidate: {value:?}");
        }
    }

    #[test]
    fn musiclist_m3u8_projection_prioritizes_filename_then_title_and_counts_once() {
        let projection = project_m3u8(&snapshot(vec![
            entry(1, 7, Some("C:\\secret\\safe.flac"), Some("Should not be written")),
            entry(2, 7, Some("C:\\secret\\#unsafe.flac"), Some("Safe fallback")),
            entry(3, 8, Some(""), Some("No path title")),
            entry(4, 9, Some("C:\\secret\\bad\nname.flac"), Some("#bad title")),
            entry(5, 10, None, None),
            entry(6, 11, Some("\\\\server\\share"), Some("UNC fallback")),
            entry(7, 12, Some("\\\\server\\share\\"), Some("#unsafe UNC title")),
            entry(
                8,
                13,
                Some("\\\\server\\share\\album\\unc.flac"),
                Some("Unused UNC title"),
            ),
        ]));

        assert_eq!(
            projection.bytes,
            b"#EXTM3U\nsafe.flac\nSafe fallback\nNo path title\nUNC fallback\nunc.flac\n"
        );
        assert_eq!(projection.total_entries, 8);
        assert_eq!(projection.written_entries, 5);
        assert_eq!(projection.filename_entries, 2);
        assert_eq!(projection.title_fallback_entries, 3);
        assert_eq!(projection.excluded_entries, 3);

        let text = String::from_utf8(projection.bytes).expect("projection must be UTF-8");
        for leaked_fragment in ["C:", "secret", "server", "share", "album", "Should not be written"] {
            assert!(
                !text.contains(leaked_fragment),
                "projection leaked source fragment {leaked_fragment:?}: {text:?}"
            );
        }
    }

    #[test]
    fn musiclist_m3u8_projection_preserves_duplicate_equal_order_and_utf8() {
        let projection = project_m3u8(&snapshot(vec![
            entry(20, 5, Some("/源目录/重复🎵.flac"), Some("unused title")),
            entry(10, 5, Some("/另一目录/重复🎵.flac"), Some("unused title")),
            entry(30, 6, Some("/trailing/"), Some("中文标题 🎧")),
        ]));

        assert_eq!(
            projection.bytes,
            "#EXTM3U\n重复🎵.flac\n重复🎵.flac\n中文标题 🎧\n".as_bytes()
        );
        assert!(!projection.bytes.starts_with(&[0xef, 0xbb, 0xbf]));
        assert!(!projection.bytes.contains(&b'\r'));
        assert!(projection.bytes.ends_with(b"\n"));
        assert_eq!(projection.total_entries, 3);
        assert_eq!(projection.written_entries, 3);
        assert_eq!(projection.filename_entries, 2);
        assert_eq!(projection.title_fallback_entries, 1);
        assert_eq!(projection.excluded_entries, 0);
    }

    #[test]
    fn musiclist_m3u8_roundtrip_preserves_matches_duplicates_and_ambiguity() {
        let temp = tempfile::TempDir::new().unwrap();
        let song = temp.path().join("song.flac");
        let title_source = temp.path().join("title-source.flac");
        let collision_a = temp.path().join("a").join("collision.flac");
        let collision_b = temp.path().join("b").join("collision.flac");
        for path in [&song, &title_source, &collision_a, &collision_b] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"fixture").unwrap();
        }
        let projection = project_m3u8(&snapshot(vec![
            entry(1, 1, Some(song.to_string_lossy().as_ref()), Some("Unused")),
            entry(2, 2, Some(song.to_string_lossy().as_ref()), Some("Unused")),
            entry(3, 3, Some("trailing/"), Some("Unique title")),
            entry(4, 4, Some(collision_a.to_string_lossy().as_ref()), Some("Collision")),
        ]));
        let playlist = temp.path().join("roundtrip.m3u8");
        fs::write(&playlist, &projection.bytes).unwrap();
        let candidates = vec![
            PlaylistImportCandidate {
                music_id: uuid::Uuid::from_u128(1).into(),
                title: "Song".into(),
                local_path: song.to_string_lossy().into_owned(),
            },
            PlaylistImportCandidate {
                music_id: uuid::Uuid::from_u128(2).into(),
                title: "Unique title".into(),
                local_path: title_source.to_string_lossy().into_owned(),
            },
            PlaylistImportCandidate {
                music_id: uuid::Uuid::from_u128(3).into(),
                title: "Collision A".into(),
                local_path: collision_a.to_string_lossy().into_owned(),
            },
            PlaylistImportCandidate {
                music_id: uuid::Uuid::from_u128(4).into(),
                title: "Collision B".into(),
                local_path: collision_b.to_string_lossy().into_owned(),
            },
        ];

        let matched = match_playlist(&parse_playlist_file(&playlist).unwrap(), &candidates);
        assert_eq!(
            matched.matched_music_ids,
            vec![
                uuid::Uuid::from_u128(1).into(),
                uuid::Uuid::from_u128(1).into(),
                uuid::Uuid::from_u128(2).into()
            ]
        );
        assert_eq!(matched.duplicate_entries, 1);
        assert_eq!(matched.title_matched_entries, 1);
        assert_eq!(matched.skipped_entries, 1);
    }

    #[test]
    fn musiclist_m3u8_projection_empty_playlist_writes_header_only() {
        let projection = project_m3u8(&snapshot(Vec::new()));

        assert_eq!(projection.bytes, b"#EXTM3U\n");
        assert_eq!(projection.total_entries, 0);
        assert_eq!(projection.written_entries, 0);
        assert_eq!(projection.filename_entries, 0);
        assert_eq!(projection.title_fallback_entries, 0);
        assert_eq!(projection.excluded_entries, 0);
    }

    #[test]
    fn musiclist_m3u8_file_sanitizes_stem_and_blocks_traversal() {
        assert_eq!(sanitize_export_stem("  trip:/\\*?\"<>|\u{7f}..  "), "trip__________");
        assert_eq!(sanitize_export_stem("  ...  "), "playlist");
        assert_eq!(sanitize_export_stem(".."), "playlist");
        assert_eq!(sanitize_export_stem("  name. .  "), "name");
        assert_eq!(sanitize_export_stem("歌曲 🎵"), "歌曲 🎵");
    }

    #[test]
    fn musiclist_m3u8_file_resolves_desktop_and_android_contracts() {
        let root = tempfile::tempdir().unwrap();
        let desktop = ExportDestinationPolicy::Desktop;
        assert_eq!(
            resolve_export_directory(&desktop, None),
            Err(ExportMusiclistM3u8ErrorKind::DestinationRequired)
        );
        assert_eq!(
            resolve_export_directory(&desktop, root.path().to_str()),
            Ok(root.path().to_path_buf())
        );
        let not_directory = root.path().join("file");
        fs::write(&not_directory, b"x").unwrap();
        assert_eq!(
            resolve_export_directory(&desktop, not_directory.to_str()),
            Err(ExportMusiclistM3u8ErrorKind::DestinationUnavailable)
        );

        let android_root = root.path().join("android-root");
        fs::create_dir(&android_root).unwrap();
        let android = ExportDestinationPolicy::Android {
            primary_shared_root: android_root.clone(),
        };
        assert_eq!(
            resolve_export_directory(&android, Some("caller-selected")),
            Err(ExportMusiclistM3u8ErrorKind::DestinationNotAllowed)
        );
        let resolved = resolve_export_directory(&android, None).unwrap();
        assert_eq!(resolved, android_root.join("Documents").join("lianyin"));
        assert!(resolved.is_dir());
    }

    #[test]
    fn musiclist_m3u8_file_commits_without_clobber_and_increments_suffix() {
        let directory = tempfile::tempdir().unwrap();
        let first = commit_m3u8_noclobber(directory.path(), "playlist", b"first").unwrap();
        let second = commit_m3u8_noclobber(directory.path(), "playlist", b"second").unwrap();
        assert_eq!(first.file_name().unwrap(), "playlist.m3u8");
        assert_eq!(second.file_name().unwrap(), "playlist (2).m3u8");
        assert_eq!(fs::read(first).unwrap(), b"first");
        assert_eq!(fs::read(second).unwrap(), b"second");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn musiclist_m3u8_file_android_direct_write_preserves_existing_and_increments_suffix() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("playlist.m3u8");
        fs::write(&original, b"original").unwrap();

        let output =
            commit_m3u8_android_direct_with_faults(directory.path(), "playlist", b"android export", &NoCommitFault)
                .unwrap();

        assert_eq!(output.file_name().unwrap(), "playlist (2).m3u8");
        assert_eq!(fs::read(original).unwrap(), b"original");
        assert_eq!(fs::read(output).unwrap(), b"android export");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }

    #[test]
    fn musiclist_m3u8_file_android_direct_write_failure_removes_incomplete_file() {
        for stage in [CommitStage::Write, CommitStage::Flush, CommitStage::Sync] {
            let directory = tempfile::tempdir().unwrap();
            let original = directory.path().join("playlist.m3u8");
            fs::write(&original, b"original").unwrap();

            assert_eq!(
                commit_m3u8_android_direct_with_faults(directory.path(), "playlist", b"replacement", &FailAt(stage),),
                Err(ExportMusiclistM3u8ErrorKind::FileCommitFailed),
                "stage {stage:?} must fail"
            );
            assert_eq!(fs::read(&original).unwrap(), b"original");
            let entries: Vec<_> = fs::read_dir(directory.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(entries, vec![original], "stage {stage:?} left an incomplete file");
        }
    }

    #[test]
    fn musiclist_m3u8_file_concurrent_commits_choose_distinct_names() {
        let directory = Arc::new(tempfile::tempdir().unwrap());
        let original = directory.path().join("mix.m3u8");
        fs::write(&original, b"original").unwrap();
        let handles: Vec<_> = [b"one".as_slice(), b"two".as_slice()]
            .into_iter()
            .map(|bytes| {
                let directory = Arc::clone(&directory);
                thread::spawn(move || commit_m3u8_noclobber(directory.path(), "mix", bytes).unwrap())
            })
            .collect();
        let outputs: Vec<_> = handles.into_iter().map(|handle| handle.join().unwrap()).collect();
        assert_ne!(outputs[0], outputs[1]);
        assert_eq!(fs::read(&original).unwrap(), b"original");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 3);
    }

    #[test]
    fn musiclist_m3u8_file_creation_failure_is_classified_and_leaves_no_temp_file() {
        let directory = tempfile::tempdir().unwrap();
        let not_directory = directory.path().join("not-a-directory");
        fs::write(&not_directory, b"untouched").unwrap();
        assert_eq!(
            commit_m3u8_noclobber(&not_directory, "playlist", b"content"),
            Err(ExportMusiclistM3u8ErrorKind::FileCommitFailed)
        );
        assert_eq!(fs::read(&not_directory).unwrap(), b"untouched");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn musiclist_m3u8_file_stage_failures_are_classified_cleaned_and_do_not_clobber() {
        for stage in [
            CommitStage::Write,
            CommitStage::Flush,
            CommitStage::Sync,
            CommitStage::Persist,
        ] {
            let directory = tempfile::tempdir().unwrap();
            let original = directory.path().join("playlist.m3u8");
            fs::write(&original, b"original").unwrap();

            assert_eq!(
                commit_m3u8_noclobber_with_faults(directory.path(), "playlist", b"replacement", &FailAt(stage)),
                Err(ExportMusiclistM3u8ErrorKind::FileCommitFailed),
                "stage {stage:?} must be classified"
            );
            assert_eq!(
                fs::read(&original).unwrap(),
                b"original",
                "stage {stage:?} clobbered the final file"
            );
            let entries: Vec<_> = fs::read_dir(directory.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(entries, vec![original], "stage {stage:?} left a temporary or half file");
        }
    }

    #[test]
    fn musiclist_m3u8_file_rejects_non_leaf_stems() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            commit_m3u8_noclobber(directory.path(), "../escape", b"content"),
            Err(ExportMusiclistM3u8ErrorKind::SafeFilenameUnavailable)
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn musiclist_m3u8_file_rejects_windows_reserved_device_names_portably() {
        for stem in [
            "cOn", "PrN", "aUx", "NuL", "CoM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LpT1",
            "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "CON.foo",
        ] {
            let directory = tempfile::tempdir().unwrap();
            assert_eq!(
                commit_m3u8_noclobber(directory.path(), stem, b"content"),
                Err(ExportMusiclistM3u8ErrorKind::SafeFilenameUnavailable),
                "reserved device stem {stem:?} must be rejected"
            );
            assert_eq!(
                fs::read_dir(directory.path()).unwrap().count(),
                0,
                "reserved device stem {stem:?} created a file"
            );
        }
    }

    #[test]
    fn musiclist_m3u8_file_enforces_portable_component_length_limits() {
        let directory = tempfile::tempdir().unwrap();
        let longest_ascii_filename = format!("{}.m3u8", "a".repeat(250));
        assert_eq!(longest_ascii_filename.len(), 255);
        assert!(is_portable_export_filename(&longest_ascii_filename));

        let ordinary_output = commit_m3u8_noclobber(directory.path(), "boundary-safe", b"content").unwrap();
        assert_eq!(ordinary_output.file_name().unwrap(), "boundary-safe.m3u8");

        let oversized_multibyte_stem = "歌".repeat(84);
        assert_eq!(
            commit_m3u8_noclobber(directory.path(), &oversized_multibyte_stem, b"content"),
            Err(ExportMusiclistM3u8ErrorKind::SafeFilenameUnavailable)
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);

        let overlong_suffix_filename = format!("{} (2).m3u8", "a".repeat(247));
        assert_eq!(overlong_suffix_filename.len(), 256);
        assert!(!is_portable_export_filename(&overlong_suffix_filename));
    }

    fn export_db() -> (tempfile::TempDir, AppDb) {
        let directory = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(directory.path()).unwrap();
        (directory, db)
    }

    fn collection(id: &str, name: &str) -> MusicList {
        MusicList {
            id: id.to_string(),
            kind: ListKind::Collection,
            name: name.to_string(),
            source_type: SourceType::Explicit,
            is_visible: true,
            ..Default::default()
        }
    }

    fn desktop_request(musiclist_id: &str, directory: &Path) -> ExportMusiclistM3u8Invoke {
        ExportMusiclistM3u8Invoke {
            musiclist_id: musiclist_id.to_string(),
            destination_directory: Some(directory.to_string_lossy().into_owned()),
        }
    }

    #[tokio::test]
    async fn musiclist_export_legacy_route_preserves_explicit_files_and_duplicate_entries() {
        // T2: actual historical schema -> migration -> export snapshot -> final
        // M3U8. A legacy metadata grouping is not proof of interchangeable files.
        use lianyin_share::structs::music::MusicId;
        use rusqlite::{Connection, params};
        use rusqlite_migration::{M, Migrations};

        let directory = tempfile::tempdir().unwrap();
        let first_id = MusicId::new();
        let second_id = MusicId::new();
        let first_path = directory.path().join("a.flac");
        let second_path = directory.path().join("b.flac");
        fs::write(&first_path, b"first file").unwrap();
        fs::write(&second_path, b"different file").unwrap();
        let mut legacy = Connection::open(directory.path().join("lianyin.db")).unwrap();
        Migrations::new(vec![
            M::up(include_str!("../../migrations/001_init_v2.sql")),
            M::up(include_str!(
                "../../migrations/002_remote_music_localization_indexes.sql"
            )),
            M::up(include_str!("../../migrations/003_music_file_name.sql")),
        ])
        .to_latest(&mut legacy)
        .unwrap();
        for (id, path, canonical) in [
            (&first_id, &first_path, None),
            (&second_id, &second_path, Some(&first_id)),
        ] {
            legacy
                .execute(
                    "INSERT INTO music(id, hash, title, local_path, canonical_id) \
                 VALUES (?1, 'legacy-shared-metadata', 'Adopted title', ?2, ?3)",
                    params![id, path.to_str().unwrap(), canonical],
                )
                .unwrap();
        }
        let list_id = "legacy-file-export";
        legacy
            .execute(
                "INSERT INTO music_list(id, kind, name) VALUES (?1, 'collection', 'Legacy files')",
                [list_id],
            )
            .unwrap();
        for (rank, music_id) in [&second_id, &first_id, &second_id].into_iter().enumerate() {
            legacy
                .execute(
                    "INSERT INTO list_music(entry_id, list_id, music_id, sort_order) VALUES (?1, ?2, ?3, ?4)",
                    params![entry_id(rank as u128 + 1), list_id, music_id, rank as i64],
                )
                .unwrap();
        }
        drop(legacy);

        let db = AppDb::new_for_test(directory.path()).unwrap();
        assert_eq!(db.resolve_music_identity(&second_id).unwrap(), Some(first_id));
        assert!(
            db.resolve_music_resources(&second_id)
                .unwrap()
                .iter()
                .all(|resource| resource.content_key.is_none())
        );
        let original_entries = db.get_list_entry_ids(list_id).unwrap();
        let output = tempfile::tempdir().unwrap();
        let response = export_musiclist_m3u8_with_policy(
            &db,
            desktop_request(list_id, output.path()),
            &ExportDestinationPolicy::Desktop,
        )
        .await
        .unwrap();
        let ExportMusiclistM3u8Return::Success(result) = response else {
            panic!("migrated collection should export successfully");
        };
        assert_eq!(
            (result.total_entries, result.written_entries, result.filename_entries),
            (3, 3, 3)
        );
        assert_eq!(
            fs::read_to_string(result.output_path).unwrap(),
            "#EXTM3U\nb.flac\na.flac\nb.flac\n"
        );
        assert_eq!(db.get_list_entry_ids(list_id).unwrap(), original_entries);
    }

    #[tokio::test]
    async fn musiclist_m3u8_handler_rejects_ineligible_and_accepts_empty_collections() {
        let (_db_directory, db) = export_db();
        let output = tempfile::tempdir().unwrap();
        let queue = MusicList {
            id: "queue".to_string(),
            kind: ListKind::Queue,
            name: "Queue".to_string(),
            is_visible: true,
            ..Default::default()
        };
        db.create_music_list(&queue).unwrap();
        assert_eq!(
            export_musiclist_m3u8_with_policy(
                &db,
                desktop_request(&queue.id, output.path()),
                &ExportDestinationPolicy::Desktop,
            )
            .await
            .unwrap(),
            ExportMusiclistM3u8Return::Failure(ExportMusiclistM3u8ErrorKind::MusiclistNotExportable)
        );

        let ordinary = collection("ordinary", "Empty list");
        db.create_music_list(&ordinary).unwrap();
        let response = export_musiclist_m3u8_with_policy(
            &db,
            desktop_request(&ordinary.id, output.path()),
            &ExportDestinationPolicy::Desktop,
        )
        .await
        .unwrap();
        let ExportMusiclistM3u8Return::Success(result) = response else {
            panic!("empty collection should export successfully");
        };
        assert_eq!(result.total_entries, 0);
        assert_eq!(fs::read(result.output_path).unwrap(), b"#EXTM3U\n");

        let default_id = crate::db::default_favorites_musiclist_id(&db).unwrap();
        assert!(matches!(
            export_musiclist_m3u8_with_policy(
                &db,
                desktop_request(&default_id, output.path()),
                &ExportDestinationPolicy::Desktop,
            )
            .await
            .unwrap(),
            ExportMusiclistM3u8Return::Success(_)
        ));

        let android_root = tempfile::tempdir().unwrap();
        let android_response = export_musiclist_m3u8_with_policy(
            &db,
            ExportMusiclistM3u8Invoke {
                musiclist_id: ordinary.id,
                destination_directory: None,
            },
            &ExportDestinationPolicy::Android {
                primary_shared_root: android_root.path().to_path_buf(),
            },
        )
        .await
        .unwrap();
        let ExportMusiclistM3u8Return::Success(android_result) = android_response else {
            panic!("Android fixed destination should export successfully");
        };
        let expected_android_directory = android_root.path().join("Documents").join("lianyin");
        assert_eq!(
            Path::new(&android_result.output_path).parent(),
            Some(expected_android_directory.as_path())
        );
    }

    #[tokio::test]
    async fn musiclist_m3u8_handler_returns_projection_counts_and_committed_path() {
        let (_db_directory, db) = export_db();
        let output = tempfile::tempdir().unwrap();
        let list = collection("partial", "../Partial:list");
        db.create_music_list(&list).unwrap();
        let present_id: lianyin_share::structs::music::MusicId = uuid::Uuid::from_u128(501).into();
        let missing_id: lianyin_share::structs::music::MusicId = uuid::Uuid::from_u128(502).into();
        db.batch_insert_music(vec![Music {
            meta: lianyin_share::structs::music::MusicMeta {
                id: present_id.clone(),
                title: "Unused title".to_string(),
                ..Default::default()
            },
            private: lianyin_share::structs::music::MusicPrivate {
                local_path: "C:\\private\\safe.flac".to_string(),
                ..Default::default()
            },
            ..Default::default()
        }])
        .unwrap();
        db.batch_insert_music(vec![Music {
            meta: lianyin_share::structs::music::MusicMeta {
                id: missing_id.clone(),
                title: "Removed".to_string(),
                ..Default::default()
            },
            ..Default::default()
        }])
        .unwrap();
        db.list_music_replace_all(&list.id, &[present_id, missing_id.clone()])
            .unwrap();
        db.delete_music_by_ids(&[missing_id.to_string()]).unwrap();

        let response = export_musiclist_m3u8_with_policy(
            &db,
            desktop_request(&list.id, output.path()),
            &ExportDestinationPolicy::Desktop,
        )
        .await
        .unwrap();
        let ExportMusiclistM3u8Return::Success(result) = response else {
            panic!("visible collection should export successfully");
        };
        assert_eq!((result.total_entries, result.written_entries), (2, 1));
        assert_eq!(
            (
                result.filename_entries,
                result.title_fallback_entries,
                result.excluded_entries
            ),
            (1, 0, 1)
        );
        assert_eq!(fs::read_to_string(&result.output_path).unwrap(), "#EXTM3U\nsafe.flac\n");
        assert_eq!(Path::new(&result.output_path).parent(), Some(output.path()));
    }

    #[tokio::test]
    async fn musiclist_m3u8_file_handler_reports_unsafe_filename_without_creating_a_file() {
        let (_db_directory, db) = export_db();
        let output = tempfile::tempdir().unwrap();
        let list = collection("reserved-name", "CON.foo");
        db.create_music_list(&list).unwrap();

        assert_eq!(
            export_musiclist_m3u8_with_policy(
                &db,
                desktop_request(&list.id, output.path()),
                &ExportDestinationPolicy::Desktop,
            )
            .await
            .unwrap(),
            ExportMusiclistM3u8Return::Failure(ExportMusiclistM3u8ErrorKind::SafeFilenameUnavailable)
        );
        assert_eq!(fs::read_dir(output.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn musiclist_m3u8_handler_enforces_platform_request_before_database_read() {
        let (_db_directory, db) = export_db();
        db.drop_sqlite_table_for_test("music_list").unwrap();
        let android_root = tempfile::tempdir().unwrap();
        let response = export_musiclist_m3u8_with_policy(
            &db,
            ExportMusiclistM3u8Invoke {
                musiclist_id: "unreadable".to_string(),
                destination_directory: Some("forbidden".to_string()),
            },
            &ExportDestinationPolicy::Android {
                primary_shared_root: android_root.path().to_path_buf(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            response,
            ExportMusiclistM3u8Return::Failure(ExportMusiclistM3u8ErrorKind::DestinationNotAllowed)
        );

        let outer_error = export_musiclist_m3u8_with_policy(
            &db,
            ExportMusiclistM3u8Invoke {
                musiclist_id: "unreadable".to_string(),
                destination_directory: None,
            },
            &ExportDestinationPolicy::Android {
                primary_shared_root: android_root.path().to_path_buf(),
            },
        )
        .await;
        assert!(outer_error.is_err(), "database failures must remain outer errors");
    }
}

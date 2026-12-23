use std::path::Path;

use lianyin_share::structs::invoke::{MusiclistImportFile, ScanMusiclistImportDirectoryReturn};

pub(crate) fn scan_directory(root: &Path) -> ScanMusiclistImportDirectoryReturn {
    let mut result = ScanMusiclistImportDirectoryReturn::default();
    if !root.is_dir() {
        result.unreadable_paths.push(".".into());
        return result;
    }
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                result
                    .unreadable_paths
                    .push(relative_name(root, error.path().unwrap_or(root)));
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u") || ext.eq_ignore_ascii_case("m3u8"))
        {
            continue;
        }
        result.files.push(MusiclistImportFile {
            file_path: path.to_string_lossy().into_owned(),
            relative_path: relative_name(root, path),
        });
    }
    result.files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    result.unreadable_paths.sort();
    result
}

fn relative_name(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    if relative.as_os_str().is_empty() {
        ".".into()
    } else {
        relative.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn musiclist_import_directory_recurses_both_formats_and_keeps_relative_names() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("nested/deep")).unwrap();
        for name in ["a.M3U", "nested/a.m3u8", "nested/deep/z.M3U8", "ignored.txt"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        let result = scan_directory(dir.path());
        assert!(result.unreadable_paths.is_empty());
        assert_eq!(
            result
                .files
                .iter()
                .map(|f| f.relative_path.as_str())
                .collect::<Vec<_>>(),
            ["a.M3U", "nested/a.m3u8", "nested/deep/z.M3U8"]
        );
        assert!(result.files.iter().all(|f| Path::new(&f.file_path).is_file()));
    }

    #[test]
    fn musiclist_import_directory_missing_root_is_not_an_empty_success() {
        let dir = tempfile::tempdir().unwrap();
        let result = scan_directory(&dir.path().join("missing"));
        assert!(result.files.is_empty());
        assert_eq!(result.unreadable_paths.len(), 1);
    }
    #[test]
    fn musiclist_import_directory_files_keep_own_relative_base_and_independent_drafts() {
        use crate::{db::AppDb, playlist_import::draft};
        use lianyin_share::structs::{invoke::CreateMusiclistImportDraftReturn, music::Music};
        let dir = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(dir.path()).unwrap();
        for (number, folder) in [(1, "one"), (2, "two/deep")] {
            let folder = dir.path().join(folder);
            fs::create_dir_all(folder.join("audio")).unwrap();
            let song = folder.join("audio/track.flac");
            fs::write(&song, b"fixture").unwrap();
            let mut music = Music::default();
            music.meta.id = uuid::Uuid::from_u128(number).into();
            music.private.local_path = song.to_string_lossy().into_owned();
            db.batch_insert_music(vec![music]).unwrap();
            fs::write(
                folder.join(if number == 1 { "list.M3U" } else { "list.m3u8" }),
                "audio/track.flac\naudio/track.flac\n",
            )
            .unwrap();
        }
        let scan = scan_directory(dir.path());
        assert_eq!(scan.files.len(), 2);
        let mut ids = Vec::new();
        for (index, file) in scan.files.iter().enumerate() {
            let CreateMusiclistImportDraftReturn::Ready {
                draft_musiclist_id,
                preview,
            } = draft::create_import_draft(&db, Path::new(&file.file_path)).unwrap()
            else {
                panic!("ready");
            };
            let expected: lianyin_share::structs::music::MusicId = uuid::Uuid::from_u128((index + 1) as u128).into();
            assert_eq!(
                db.get_list_music_ids(&draft_musiclist_id).unwrap(),
                [expected.clone(), expected]
            );
            assert_eq!(preview.duplicate_entries, 1);
            ids.push(draft_musiclist_id);
        }
        assert_ne!(ids[0], ids[1]);
        draft::confirm_import_draft(&db, &ids[0], None).unwrap();
        draft::cancel_import_draft(&db, &ids[1]).unwrap();
        assert!(db.get_music_list(&ids[0]).unwrap().unwrap().is_visible);
        assert!(db.get_music_list(&ids[1]).unwrap().is_none());
    }
}

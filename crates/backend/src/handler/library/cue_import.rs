//! The library's staging area is outside discovery, statistics and audio
//! cleanup. Publish the finished set with one rename on the same volume.
use std::{fs, path::Path};

use anyhow::Result;
use lianyin_media::cue::CueAlbum;
use lianyin_share::structs::invoke::{ImportCueInvoke, ImportCueReturn};
use tracing::warn;

use super::{Handler, scan::ScanHints};
use crate::resource_publication::MainLibrary;

impl Handler {
    pub async fn import_cue(&self, params: ImportCueInvoke) -> Result<ImportCueReturn> {
        let handler = self.clone();
        tokio::task::spawn_blocking(move || handler.import_cue_file(Path::new(&params.path))).await?
    }

    fn import_cue_file(&self, path: &Path) -> Result<ImportCueReturn> {
        let Some(main) = MainLibrary::current(&self.db)?.filter(|root| root.path.is_dir()) else {
            return Ok(ImportCueReturn::MainLibraryUnavailable);
        };
        let album = match CueAlbum::open(path) {
            Ok(album) => album,
            Err(error) => {
                warn!(%error, "Cannot read CUE image");
                return Ok(ImportCueReturn::InvalidImage);
            }
        };
        let target = main.path.join(album.directory());
        let tracks: Vec<_> = album.files().map(|name| target.join(name)).collect();
        let mut reused = target.try_exists()?;
        if !reused {
            let staging = main.path.join(".tmp");
            fs::create_dir_all(&staging)?;
            let stage = tempfile::Builder::new().prefix("cue-").tempdir_in(staging)?;
            album.write_tracks(stage.path(), || self.shutdown_requested.is_cancelled())?;
            if !MainLibrary::accepts(&self.db, &main.id, &main.path)? {
                return Ok(ImportCueReturn::MainLibraryUnavailable);
            }
            anyhow::ensure!(!self.shutdown_requested.is_cancelled(), "CUE import cancelled");
            // A concurrent import can have published this batch during encoding.
            // A partial destination belongs to the user, even if it is empty.
            reused = target.try_exists()?;
            if !reused && let Err(error) = fs::rename(stage.path(), &target) {
                if !target.try_exists()? {
                    return Err(error.into());
                }
                reused = true;
            }
        }
        if reused && !tracks.iter().all(|file| file.is_file()) {
            return Ok(ImportCueReturn::DestinationConflict);
        }
        let paths = ScanHints {
            subtrees: [target].into(),
            ..Default::default()
        };
        let (initial_scan, _) = self.scan_added_content(&main.id, Some(paths));
        Ok(ImportCueReturn::Published {
            library_id: main.id,
            reused,
            initial_scan,
        })
    }
}

#[cfg(test)]
#[tokio::test]
async fn cue_import_publishes_once_and_respects_removed_tracks() {
    use lianyin_share::structs::{invoke::LibraryInitialScan, library::Library};
    let ctx = super::remove_library_tests::Context::new("cue-import").await;
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("Main");
    fs::create_dir(&main).unwrap();
    let mut library = Library::new("main".into(), &main).unwrap();
    library.private.is_default = true;
    ctx.handler.db.create_library(&library).unwrap();
    let path = dir.path().join("disc.cue");
    let image = dir.path().join("disc.flac");
    let bytes = include_bytes!("../../../tests/fixtures/network_audio/short-blocks.flac");
    fs::write(&image, bytes).unwrap();
    fs::write(
        &path,
        "FILE \"disc.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nINDEX 01 00:00:12\n",
    )
    .unwrap();
    let import = || {
        ctx.handler.import_cue(ImportCueInvoke {
            path: path.to_string_lossy().into_owned(),
        })
    };
    assert_eq!(
        import().await.unwrap(),
        ImportCueReturn::Published {
            library_id: "main".into(),
            reused: false,
            initial_scan: LibraryInitialScan::Started
        }
    );
    ctx.handler.scrape_scheduler.drain_root_scans().await;
    let target = main.join(CueAlbum::open(&path).unwrap().directory());
    assert!(ctx.handler.db.find_library_by_path(&target).unwrap().is_some());
    assert!(matches!(
        import().await.unwrap(),
        ImportCueReturn::Published { reused: true, .. }
    ));
    ctx.handler.scrape_scheduler.drain_root_scans().await;
    fs::remove_file(target.join("02.flac")).unwrap();
    assert_eq!(import().await.unwrap(), ImportCueReturn::DestinationConflict);
    assert_eq!(fs::read(image).unwrap(), bytes);
    ctx.cleanup().await;
}

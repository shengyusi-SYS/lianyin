//! A folder keeps its normal local open checks. Only the selected playback
//! reads the file. No separate download or background hash pass.
use std::{
    io::{Seek, SeekFrom},
    ops::RangeInclusive,
    path::PathBuf,
    sync::Arc,
};

use futures_util::StreamExt;
use lianyin_share::structs::{
    request::{PlaybackSourceScope, PlaybackSourceStage},
    settings::AudioRetention,
};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use super::{CatalogSource, Cause, Origin, PlaybackFileDownload, RangeStream, range_error};
use crate::{
    db::AppDb,
    music_player::source_outcome::io_failure,
    resource_reader::{LocalResourceReadError, LocalResourceReadIdentity, open_selected_file},
};

#[derive(Clone)]
pub(super) struct Folder {
    db: AppDb,
    path: PathBuf,
    identity: LocalResourceReadIdentity,
}

impl PlaybackFileDownload {
    pub(super) async fn folder(db: AppDb, path: &str, identity: &LocalResourceReadIdentity) -> Option<Arc<Self>> {
        let root = identity.origin.root.as_deref()?;
        if identity.origin.independent()
            || db.complete_copy_sender().library_retention(Some(root)).effective() == AudioRetention::Direct
        {
            return None;
        }
        let length = identity.file_version?.size;
        if length == 0 {
            return None;
        }
        let resource = identity.transfer_constraint();
        let scope = serde_json::to_vec(&("folder", &resource, length)).ok()?;
        let version = resource.pins_file_bytes(length).then(|| blake3::hash(&scope));
        let origin = Folder {
            db: db.clone(),
            path: path.into(),
            identity: identity.clone(),
        };
        Self::acquire(
            db,
            Origin::Folder(origin),
            CatalogSource {
                music_id: identity.requested_music_id.clone(),
                constraint: identity.constraint(),
                peer: None,
                format: None,
                derivation: Default::default(),
            },
            resource,
            length,
            version,
        )
        .await
    }
}

fn io(error: std::io::Error) -> Cause {
    io_failure(
        error.kind(),
        PlaybackSourceStage::Read,
        PlaybackSourceScope::LocalFileRead,
    )
    .cause
}

impl Folder {
    pub(super) async fn open(&self, bytes: RangeInclusive<u64>) -> Result<RangeStream, Cause> {
        let selected = self.clone();
        let expected = self.identity.file_version.ok_or(Cause::SourceResolutionUnavailable)?;
        let length = bytes.end() - bytes.start() + 1;
        let (file, check) = tokio::task::spawn_blocking(move || {
            let mut file =
                open_selected_file(&selected.db, &selected.path, &selected.identity).map_err(|error| match error {
                    LocalResourceReadError::Io(e) => io(e),
                    _ => Cause::SourceResolutionUnavailable,
                })?;
            file.seek(SeekFrom::Start(*bytes.start())).map_err(io)?;
            let check = file.try_clone().map_err(io)?;
            Ok::<_, Cause>((tokio::fs::File::from_std(file), tokio::fs::File::from_std(check)))
        })
        .await
        .map_err(|_| Cause::SourceResolutionUnavailable)??;
        let mut body = ReaderStream::with_capacity(file.take(length), 64 * 1024);
        Ok(Box::pin(async_stream::try_stream! {
            let mut remaining = length;
            while let Some(chunk) = body.next().await {
                let chunk = chunk.map_err(|error|range_error(io(error)))?;
                remaining -= chunk.len() as u64;
                // The final bytes may complete a publication. Check the same
                // open handle before handing them to the writer.
                if remaining == 0 {
                    let metadata = check.metadata().await.map_err(|error|range_error(io(error)))?;
                    if lianyin_media::file_identity::resource_file_version(&metadata).ok() != Some(expected) {
                        Err(range_error(Cause::SourceResolutionUnavailable))?;
                    }
                }
                yield chunk;
            }
            if remaining != 0 { Err(range_error(Cause::Transport))?; }
        }))
    }
}

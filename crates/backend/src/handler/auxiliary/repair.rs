//! Scans repair adopted artwork through the auxiliary owner, without metadata work.
use super::{AuxiliarySources, Handler};
use anyhow::Result;
use futures_util::{StreamExt, stream};
use lianyin_share::structs::{
    emit::{EmitSenderTrait, RemoteCoversDownloadedMsg},
    library::LibraryScanScope,
    music::MusicId,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use tokio_util::sync::CancellationToken;

impl Handler {
    #[tracing::instrument(name = "diagnostic_context", skip_all, fields(stage = "artwork_repair", library_id = root, external))]
    pub(crate) async fn repair_library_cover_files(
        &self,
        root: &str,
        external: bool,
        cancelled: Option<&CancellationToken>,
        scan_scope: Option<&LibraryScanScope>,
    ) -> Result<()> {
        let automatic = self.db.get_backend_settings()?.automatic_auxiliary_fetch;
        if external && !automatic {
            return Ok(());
        }
        let db = self.db.clone();
        let root = root.to_owned();
        let scan_scope = scan_scope.cloned();
        let missing = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut groups = BTreeMap::<String, BTreeSet<MusicId>>::new();
            let mut collect_references = |library_id: &str, descendants| -> Result<()> {
                for (id, hash) in db.library_cover_references(library_id, descendants)? {
                    groups.entry(hash).or_default().insert(id);
                }
                Ok(())
            };
            if let Some(scope) = scan_scope {
                let directories = scope.direct_directories.iter().map(|path| (path, false));
                let subtrees = scope.subtrees.iter().map(|path| (path, true));
                for (path, descendants) in directories.chain(subtrees) {
                    if let Some(library) = db.find_library_by_path(Path::new(path))? {
                        collect_references(&library.meta.id, descendants)?;
                    }
                }
            } else {
                collect_references(&root, true)?;
            }
            let files = lianyin_share::cover::cover_files()?;
            groups.retain(|hash, _| !files.exists(hash));
            Ok(groups)
        })
        .await??;
        let sources = if automatic {
            AuxiliarySources::NonPeer
        } else {
            AuxiliarySources::Local
        };
        let results = stream::iter(missing.into_iter().map(|(hash, ids)| async move {
            if cancelled.is_some_and(CancellationToken::is_cancelled) {
                return Ok(false);
            }
            let mut obtained = false;
            // Shared artwork is checked/fetched once. Another copy may supply
            // the same reference when the first resource is temporarily unreadable.
            for id in &ids {
                if cancelled.is_some_and(CancellationToken::is_cancelled) {
                    break;
                }
                match self.acquire_cover_from_sources(id, sources, Some(&hash)).await {
                    Ok(super::CoverAcquisition::Available(_)) => {
                        obtained = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(error) => tracing::debug!(%error, "scan artwork source unavailable"),
                }
            }
            self.emit_sender
                .remote_covers_downloaded(RemoteCoversDownloadedMsg {
                    cover_hashes: if obtained { vec![hash.clone()] } else { vec![] },
                    settled_hashes: vec![hash],
                    settled_music_ids: ids.into_iter().collect(),
                    ..Default::default()
                })
                .await;
            Ok::<_, anyhow::Error>(!obtained && !cancelled.is_some_and(CancellationToken::is_cancelled))
        }))
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
        let mut unavailable = 0;
        for result in results {
            unavailable += usize::from(result?);
        }
        if unavailable > 0 {
            tracing::warn!(unavailable, "Artwork repair incomplete");
        }
        Ok(())
    }
}

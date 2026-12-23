//! One local extraction path for background work and explicit refresh.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result};
use lianyin_share::structs::{
    music::{Music, MusicId, MusicMeta},
    resource::ResourceFileVersion,
};
use tokio::sync::OwnedSemaphorePermit;

use super::ScrapeScheduler;
use crate::db::{AppDb, ResourceMetadataTask};
use crate::local_read_limits::SourceReadPermit;

pub(super) struct CommittedMetadata {
    pub music: Music,
    pub lyrics_changed: bool,
    pub lyrics_error: Option<anyhow::Error>,
}

async fn settle_failure(scheduler: &ScrapeScheduler, task: &ResourceMetadataTask, error: &anyhow::Error) {
    if scheduler.shutdown.is_cancelled() {
        return;
    }
    let db = &scheduler.db;
    let mut owner = None;
    if error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            )
        })
    }) {
        match db.mark_local_resource_missing(task.observation) {
            Ok(id) => owner = id,
            Err(error) => {
                tracing::warn!(music_id = %task.music_id, error = %error, "记录缺失资源失败")
            }
        }
    }
    if let Err(error) = db.finish_resource_metadata(task, false) {
        tracing::warn!(music_id = %task.music_id, error = %error, "结算元数据失败任务失败，重启恢复仍会重置领取");
    }
    scheduler.publish_resource_ids(owner).await;
}

fn reobserve_and_requeue(db: &AppDb, task: &ResourceMetadataTask, version: ResourceFileVersion) -> Result<()> {
    if let Some(current) = db.prepare_resource_metadata(task, version)? {
        db.requeue_resource_metadata(&current)?;
    }
    Ok(())
}

struct ReadSlot {
    _global: OwnedSemaphorePermit,
    _source: Arc<SourceReadPermit>,
}

async fn read_with_slot<T: Send + 'static>(
    slot: &Arc<ReadSlot>,
    read: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let slot = slot.clone();
    blocking::unblock(move || {
        let _slot = slot;
        read()
    })
    .await
}

pub(super) async fn scrape_claimed_resource(
    scheduler: &ScrapeScheduler,
    claim: ResourceMetadataTask,
    on_metadata_commit: impl FnOnce(&MusicId, &MusicId),
) -> Result<Option<CommittedMetadata>> {
    let source = Arc::new(
        scheduler
            .metadata_source_reads
            .acquire(Path::new(&claim.local_path))
            .await,
    );
    scrape_claimed_resource_with_source(scheduler, claim, source, on_metadata_commit).await
}

pub(super) async fn scrape_claimed_resource_with_source(
    scheduler: &ScrapeScheduler,
    claim: ResourceMetadataTask,
    source: Arc<SourceReadPermit>,
    on_metadata_commit: impl FnOnce(&MusicId, &MusicId),
) -> Result<Option<CommittedMetadata>> {
    let db = &scheduler.db;
    // Explicit refresh and automatic extraction share the same allowance.
    // A cancelled waiter cannot release a still-running blocking read.
    let slot = Arc::new(ReadSlot {
        _global: scheduler.metadata_slots.clone().acquire_owned().await?,
        _source: source,
    });
    let path = claim.local_path.clone();
    let version = match read_with_slot(&slot, move || {
        Ok(lianyin_media::file_identity::resource_file_version(
            &std::fs::metadata(path)?,
        )?)
    })
    .await
    {
        Ok(version) => version,
        Err(error) => {
            settle_failure(scheduler, &claim, &error).await;
            return Err(error);
        }
    };
    let previous_music_id = claim.music_id.clone();
    let task = match db.prepare_resource_metadata(&claim, version) {
        Ok(Some(task)) => task,
        Ok(None) => return Ok(None),
        Err(error) => {
            settle_failure(scheduler, &claim, &error).await;
            return Err(error);
        }
    };
    if task.observation != claim.observation {
        // Reobservation can create hash work while its worker is asleep.
        scheduler.notify_new_pending();
    }
    let result = extract_and_commit(scheduler, &task, previous_music_id, &slot, on_metadata_commit).await;
    if let Err(error) = &result {
        settle_failure(scheduler, &task, error).await;
    }
    result
}

async fn extract_and_commit(
    scheduler: &ScrapeScheduler,
    task: &ResourceMetadataTask,
    previous_music_id: MusicId,
    slot: &Arc<ReadSlot>,
    on_metadata_commit: impl FnOnce(&MusicId, &MusicId),
) -> Result<Option<CommittedMetadata>> {
    let db = &scheduler.db;
    let expected = task.observation.file_version;
    let depth = if db.resource_metadata_is_basic(task.observation.instance_id)? {
        lianyin_media::metadata::MetadataReadDepth::Basic
    } else {
        lianyin_media::metadata::MetadataReadDepth::Complete
    };
    let path = task.local_path.clone();
    let (version, parsed) = read_with_slot(slot, move || {
        let path = Path::new(&path);
        let before = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(path)?)?;
        if before != expected {
            return Ok::<_, anyhow::Error>((before, None));
        }
        let parsed = lianyin_media::metadata::scrape_music_metadata_with_depth(path, depth);
        let after = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(path)?)?;
        if after != expected {
            return Ok((after, None));
        }
        Ok((after, Some(parsed?)))
    })
    .await?;
    if version != expected {
        reobserve_and_requeue(db, task, version)?;
        return Ok(None);
    }
    let parsed = parsed.context("resource metadata extraction did not produce a result")?;
    let music =
        super::prepare_scraped_music_for_commit(parsed.music, task.music_id.clone(), Path::new(&task.local_path));
    let Some(committed_task) = db.commit_resource_metadata_with_covers(task, &music, &parsed.cover)? else {
        return Ok(None);
    };
    if !committed_task.redirects.is_empty() {
        super::notify_resource_published(
            lianyin_share::structs::resource::ResourceContentConfirmation::Confirmed {
                music_id: committed_task.music_id.clone(),
                redirects: committed_task.redirects.clone(),
            },
        );
    }
    let task = &committed_task;
    on_metadata_commit(&task.music_id, &previous_music_id);

    #[cfg(test)]
    {
        let gate = scheduler.lyrics_read_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.reached.notify_one();
            gate.resume.notified().await;
        }
    }

    let path = task.local_path.clone();
    let music_id = task.music_id.clone();
    let lyrics = read_with_slot(slot, move || {
        let path = Path::new(&path);
        let before = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(path)?)?;
        if before != expected {
            return Ok::<_, anyhow::Error>((before, None));
        }
        let row = crate::lyrics_scrape::build_music_lyrics_row_for_path(music_id, path, parsed.embedded_lyrics)?;
        let after = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(path)?)?;
        Ok((after, row))
    })
    .await;
    let (lyrics_changed, lyrics_error) = match lyrics {
        Ok((version, _)) if version != expected => {
            reobserve_and_requeue(db, task, version)?;
            return Ok(None);
        }
        Ok((_, row)) => match db.commit_resource_lyrics(task, row) {
            Ok(Some(changed)) => (changed, None),
            Ok(None) => return Ok(None),
            Err(error) => (false, Some(error)),
        },
        Err(error) => (false, Some(error)),
    };
    if !db.finish_resource_metadata(task, true)? {
        return Ok(None);
    }
    let music = db
        .get_music_file_detail(&task.music_id)?
        .context("committed catalog disappeared")?;
    Ok(Some(CommittedMetadata {
        music,
        lyrics_changed,
        lyrics_error,
    }))
}

pub(super) fn metadata_event_metas(db: &AppDb, music: &Music, previous_music_id: &MusicId) -> Result<Vec<MusicMeta>> {
    let mut metas = vec![music.meta.clone()];
    // File replacement changes the binding. Wake consumers of the old catalog
    // as well; the common publisher resolves both to current display metadata.
    if previous_music_id != &music.meta.id
        && let Some(previous) = db.get_music_file_detail(previous_music_id)?
    {
        metas.push(previous.meta);
    }
    Ok(metas)
}

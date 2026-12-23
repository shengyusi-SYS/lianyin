//! Associate remote responses explicitly before the catalog transaction.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, ensure};
use lianyin_share::structs::{
    music::{MusicId, MusicMeta},
    request::SharedMusicSummary,
    resource::CatalogEntryOrigin,
};

use crate::db::{AppDb, RemoteMusicLocalizationInput, RemoteMusicLocalizationResult};

pub(crate) fn unique_music_ids_preserving_order(music_ids: &[MusicId]) -> Vec<MusicId> {
    let mut seen = HashSet::with_capacity(music_ids.len());
    music_ids
        .iter()
        .filter(|id| seen.insert((*id).clone()))
        .cloned()
        .collect()
}

pub(crate) fn map_available_summaries(
    requested_ids: &[MusicId],
    summaries: &[SharedMusicSummary],
) -> Result<HashMap<MusicId, SharedMusicSummary>> {
    let expected: HashSet<_> = requested_ids.iter().collect();
    let mut mapped = HashMap::with_capacity(summaries.len());
    for summary in summaries {
        ensure!(
            expected.contains(&summary.requested_music_id),
            "remote returned an unrequested music id: {}",
            summary.requested_music_id
        );
        ensure!(
            summary.meta.id == summary.resolved_music_id,
            "remote resolved music id does not match metadata id"
        );
        ensure!(
            mapped
                .insert(summary.requested_music_id.clone(), summary.clone())
                .is_none(),
            "remote returned a duplicate requested music id: {}",
            summary.requested_music_id
        );
    }
    Ok(mapped)
}

/// Page data remains usable when the exact detail is unavailable.
pub(crate) fn library_summary(page: &MusicMeta, detail: Option<SharedMusicSummary>) -> SharedMusicSummary {
    match detail {
        Some(detail) => library_detail(
            detail,
            page.position_sources.iter().flatten().filter_map(|s| s.origin.as_ref()),
        ),
        None => SharedMusicSummary {
            requested_music_id: page.id.clone(),
            resolved_music_id: page.id.clone(),
            meta: page.clone(),
            catalog_metadata: None,
            known_empty_groups: Vec::new(),
        },
    }
}

/// An exact read spans all public libraries. It may refresh an admitted
/// original, never grant another library's entries or their file tags.
pub(crate) fn library_detail<'a>(
    mut detail: SharedMusicSummary,
    allowed: impl Iterator<Item = &'a CatalogEntryOrigin> + Clone,
) -> SharedMusicSummary {
    if let Some(mut sources) = detail.meta.position_sources.take() {
        sources.retain(|source| {
            source.origin.as_ref().is_some_and(|origin| {
                allowed
                    .clone()
                    .any(|a| a.issuer == origin.issuer && a.entry == origin.entry)
            })
        });
        if let Some(metadata) = &mut detail.catalog_metadata {
            metadata.meta.set_shared_position_sources(sources.clone());
        }
        detail.meta.set_shared_position_sources(sources);
    }
    detail
}

pub(super) fn map_complete_summaries(
    requested_ids: &[MusicId],
    summaries: &[SharedMusicSummary],
) -> Result<HashMap<MusicId, SharedMusicSummary>> {
    let mapped = map_available_summaries(requested_ids, summaries)?;
    ensure!(
        requested_ids.iter().all(|id| mapped.contains_key(id)),
        "remote music summary response is incomplete"
    );
    Ok(mapped)
}

pub(super) fn bind_summaries(
    requested_ids: &[MusicId],
    mapped: &HashMap<MusicId, SharedMusicSummary>,
) -> Vec<RemoteMusicLocalizationInput> {
    requested_ids
        .iter()
        .filter_map(|requested_id| {
            let summary = mapped.get(requested_id)?;
            Some(RemoteMusicLocalizationInput {
                requested_music_id: requested_id.clone(),
                resolved_music_id: summary.resolved_music_id.clone(),
                meta: summary.meta.clone(),
            })
        })
        .collect()
}

pub(crate) struct LocalizedRemoteSummaries {
    pub(crate) local_ids_by_requested: HashMap<MusicId, MusicId>,
    pub(crate) updated_metas: Vec<MusicMeta>,
    pub(crate) identity_redirects: Vec<lianyin_share::structs::resource::MusicIdentityRedirect>,
}

pub(crate) fn localize_summaries(
    db: &AppDb,
    endpoint_id: &str,
    requested_ids: &[MusicId],
    summaries: &[SharedMusicSummary],
) -> Result<LocalizedRemoteSummaries> {
    let mapped = map_available_summaries(requested_ids, summaries)?;
    let inputs = bind_summaries(requested_ids, &mapped);
    let result = db.localize_remote_music_batch(endpoint_id, &inputs)?;
    ensure!(
        result.local_music_ids.len() == inputs.len(),
        "remote localization returned an incomplete ordered mapping"
    );
    Ok(LocalizedRemoteSummaries {
        local_ids_by_requested: inputs
            .into_iter()
            .zip(result.local_music_ids)
            .map(|(input, local_id)| (input.requested_music_id, local_id))
            .collect(),
        updated_metas: result.updated_metas,
        identity_redirects: result.identity_redirects,
    })
}

pub(super) fn localize_page(
    db: &AppDb,
    endpoint_id: &str,
    metas: &[MusicMeta],
) -> Result<RemoteMusicLocalizationResult> {
    let inputs: Vec<_> = metas
        .iter()
        .map(|meta| RemoteMusicLocalizationInput {
            requested_music_id: meta.id.clone(),
            resolved_music_id: meta.id.clone(),
            meta: meta.clone(),
        })
        .collect();
    db.localize_remote_music_batch(endpoint_id, &inputs)
}

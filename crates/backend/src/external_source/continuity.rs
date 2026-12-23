//! Source-local move candidates. Resource identity/commit stays in AppDb.
use super::{ExternalEntry, ExternalSourceError, http::ExternalReadTarget};
use crate::{
    db::{AppDb, ExternalResource},
    favorite_sync::catalog_update::CatalogOperation,
    handler::Handler,
};
use anyhow::Result;
use lianyin_share::structs::{
    music::MusicId,
    resource::{ResourceInstanceId, ResourceMoveKey, ResourceSourceBasis},
};
use std::collections::{HashMap, HashSet};

pub(super) struct ExternalMoveIndex {
    by_key: HashMap<ResourceMoveKey, Vec<ResourceInstanceId>>,
    sources: HashMap<ResourceInstanceId, (ExternalResource, ResourceSourceBasis)>,
    unconfirmed_sources: HashSet<String>,
}

impl ExternalMoveIndex {
    pub(super) fn load(db: &AppDb, root: &str) -> Result<Self> {
        let mut index = Self {
            by_key: HashMap::new(),
            sources: HashMap::new(),
            unconfirmed_sources: HashSet::new(),
        };
        for (source, basis) in db.external_move_source_bases(root)? {
            let keys = basis.move_keys();
            if keys.is_empty() {
                continue;
            }
            for key in keys {
                index.by_key.entry(key).or_default().push(source.instance_id);
            }
            index.sources.insert(source.instance_id, (source, basis));
        }
        Ok(index)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    pub(super) fn observed(&mut self, id: ResourceInstanceId) {
        self.sources.remove(&id);
    }

    pub(super) fn preserve_unconfirmed(&mut self, candidates: &[(u8, ExternalResource)]) {
        self.unconfirmed_sources
            .extend(candidates.iter().map(|(_, source)| source.native_id.clone()));
    }

    pub(super) fn exclude_unconfirmed_from_removal(self, inventory: &mut HashSet<String>) {
        inventory.extend(self.unconfirmed_sources);
    }

    pub(super) fn candidates(&self, entry: &ExternalEntry) -> Vec<(u8, ExternalResource)> {
        let basis = ResourceSourceBasis::from_music(&entry.music);
        let ids: HashSet<_> = basis
            .move_keys()
            .iter()
            .filter_map(|key| self.by_key.get(key))
            .flatten()
            .copied()
            .collect();
        let mut scored: Vec<_> = ids
            .into_iter()
            .filter_map(|id| {
                let (source, previous) = self.sources.get(&id)?;
                let score = previous.move_match_score(&basis);
                (score > 0 && source.native_id != entry.native_id).then_some((score, source))
            })
            .collect();
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored
            .into_iter()
            .map(|(score, source)| (score, source.clone()))
            .collect()
    }
}

impl Handler {
    pub(super) async fn observe_external_move_sources(
        &self,
        op: &CatalogOperation,
        root: &str,
        candidates: &[(u8, ExternalResource)],
    ) -> Result<Vec<ExternalResource>> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let config = self
            .db
            .external_source_config(root)?
            .ok_or(ExternalSourceError::Unavailable)?;
        let mut missing = Vec::new();
        let mut best_missing = 0;
        for &(score, ref candidate) in candidates {
            if score < best_missing {
                break;
            }
            // A failed page or an old available=false flag alone never proves
            // that a source location is absent now.
            match self
                .catalog_request(
                    op,
                    ExternalReadTarget::observe(&config.connection, &candidate.native_id),
                )
                .await
            {
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.downcast_ref::<ExternalSourceError>(),
                        Some(ExternalSourceError::Missing)
                    ) =>
                {
                    best_missing = score;
                    missing.push(candidate.clone());
                }
                Err(error) => return Err(error),
            }
        }
        Ok(missing)
    }

    pub(super) fn commit_external_move(
        &self,
        op: &CatalogOperation,
        root: &str,
        revision: u64,
        index: &mut ExternalMoveIndex,
        entry: &ExternalEntry,
        mut missing: Vec<ExternalResource>,
    ) -> Result<Option<MusicId>> {
        // Another branch may already have observed or consumed an old location.
        if missing
            .iter()
            .any(|candidate| !index.sources.contains_key(&candidate.instance_id))
        {
            return Ok(None);
        }
        let moved = op.commit_prepared(|| {
            for candidate in &missing {
                op.record_library_changes(self.db.mark_external_missing(
                    candidate.instance_id,
                    candidate.revision,
                    &candidate.version,
                )?)?;
            }
            if missing.len() == 1 {
                let previous = missing.remove(0);
                let (_, changed) = self
                    .db
                    .restore_external_resource_move(root, revision, &previous, entry)?
                    .ok_or(crate::db::CatalogSourceChanged)?;
                op.record_library_changes(changed)?;
                index.sources.remove(&previous.instance_id);
                tracing::debug!("Restored a unique source-local resource location");
                return Ok(Some(previous.music_id));
            }
            Ok(None)
        })?;
        if moved.is_some() {
            self.publish_catalog_scope(op, None);
        }
        Ok(moved)
    }
}

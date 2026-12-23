//! Shared adoption transaction; exact requests never create library membership.

use super::*;

impl SqliteStore {
    pub(crate) fn prepare_exact_catalog_update_page(
        &self,
        source_endpoint_id: &str,
        summaries: &[SharedMusicSummary],
    ) -> Result<CatalogPageCommit> {
        self.prepare_catalog_adoption_page(source_endpoint_id, summaries, |_| Ok(()), None)
    }

    pub(crate) fn decide_exact_catalog_update_page(
        &self,
        source_endpoint_id: &str,
        previews: &[CatalogMetadataDifference],
        decision: &CatalogUpdateDecision,
    ) -> Result<CatalogReviewCommit> {
        self.decide_catalog_adoption_page(source_endpoint_id, previews, decision, |_| Ok(()))
    }

    pub(super) fn prepare_catalog_adoption_page(
        &self,
        source_endpoint_id: &str,
        summaries: &[SharedMusicSummary],
        validate: impl FnOnce(&Connection) -> Result<()>,
        library_id: Option<&str>,
    ) -> Result<CatalogPageCommit> {
        ensure!(summaries.len() <= 200, "catalog update page exceeds 200 entries");
        let mut seen = BTreeSet::new();
        let inputs = summaries
            .iter()
            .map(|summary| {
                ensure!(
                    seen.insert(summary.requested_music_id.clone()),
                    "duplicate catalog page input"
                );
                ensure!(
                    summary.meta.id == summary.resolved_music_id,
                    "catalog summary resolution mismatch"
                );
                if let Some(metadata) = &summary.catalog_metadata {
                    ensure!(
                        metadata.meta == summary.meta,
                        "catalog detail does not describe its summary"
                    );
                }
                Ok(RemoteMusicLocalizationInput {
                    requested_music_id: summary.requested_music_id.clone(),
                    resolved_music_id: summary.resolved_music_id.clone(),
                    meta: summary.meta.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let (mut localization, (differences, full_updates, library_members_changed, position_links)) = self
            .with_localized_remote_musics(
                source_endpoint_id,
                &inputs,
                |tx| validate(tx),
                |tx, localization| {
                    let mut differences = Vec::new();
                    let mut full_updates = Vec::new();
                    let mut current = Vec::new();
                    let mut stale = Vec::new();
                    for (summary, local_id) in summaries.iter().zip(&localization.local_music_ids) {
                        if localization.stale_requested_ids.contains(&summary.requested_music_id) {
                            stale.push(local_id);
                            continue;
                        }
                        if library_id.is_some() {
                            current.push(local_id.clone());
                        }
                        let incoming = summary.catalog_metadata.clone().unwrap_or_else(|| CatalogMetadata {
                            meta: summary.meta.clone(),
                            ..Default::default()
                        });
                        let remote_source = RemoteSource {
                            endpoint_id: source_endpoint_id.to_owned(),
                            remote_id: summary.requested_music_id.clone(),
                        };
                        // Older peers do not prove explicit emptiness by omission.
                        let known_empty = if summary.catalog_metadata.is_some() {
                            summary.known_empty_groups.as_slice()
                        } else {
                            &[]
                        };
                        let (difference, updated) =
                            adoption::compare_update(tx, local_id, &remote_source, &incoming, known_empty)?;
                        differences.extend(difference);
                        full_updates.extend(updated);
                    }
                    let mut changed = false;
                    let mut links = Vec::new();
                    if let Some(library) = library_id {
                        let positions = serde_json::to_string(
                            &localization.admitted.iter().map(|(_, id)| *id).collect::<Vec<_>>(),
                        )?;
                        changed = admit_library_members(tx, library, &current)?;
                        // Use only this response's observations. Looking them
                        // up by locator would expand other libraries' grants.
                        changed |= tx.execute(
                            "INSERT INTO catalog_position_library(library_id,music_id,member_id)
                             SELECT m.library_id,p.music_id,p.id FROM catalog_position_member p
                             JOIN catalog_library_member m ON m.music_id=p.music_id
                              WHERE m.library_id=?1 AND p.id IN (SELECT value FROM json_each(?2))
                             ON CONFLICT DO NOTHING",
                            params![library, positions],
                        )? != 0;
                        // Exact content confirmation between pages can merge two
                        // observations. The library link survives that update in
                        // place. Retain its rowid only for this in-memory inventory.
                        // A stale response neither grants nor withdraws membership.
                        links = tx
                            .prepare_cached(
                                "SELECT rowid FROM catalog_position_library INDEXED BY idx_position_library_member
                                 WHERE library_id=?1 AND member_id IN (
                                    SELECT value FROM json_each(?2)
                                    UNION ALL SELECT id FROM catalog_position_member
                                    WHERE music_id IN (SELECT value FROM json_each(?3))
                                 )",
                            )?
                            .query_map(params![library, positions, serde_json::to_string(&stale)?], |r| {
                                r.get(0)
                            })?
                            .collect::<rusqlite::Result<_>>()?;
                    }
                    Ok((differences, full_updates, changed, links))
                },
            )?;
        localization.updated_metas.extend(full_updates);
        Ok(CatalogPageCommit {
            position_links,
            library_members_changed,
            localization,
            differences,
        })
    }

    pub(super) fn decide_catalog_adoption_page(
        &self,
        source_endpoint_id: &str,
        previews: &[CatalogMetadataDifference],
        decision: &CatalogUpdateDecision,
        validate: impl FnOnce(&Connection) -> Result<()>,
    ) -> Result<CatalogReviewCommit> {
        ensure!(previews.len() <= 200, "catalog review page exceeds 200 entries");
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        validate(&tx)?;
        let mut stale = false;
        for preview in previews {
            let remote_ids = [preview.remote_music_id.as_str()];
            let identities = resource::remote_identities_in_conn(&tx, source_endpoint_id, &remote_ids)?;
            ensure!(
                identities.get(preview.remote_music_id.as_str()) == Some(&preview.music_id),
                CatalogSourceChanged
            );
            stale |= !adoption::preview_still_current(&tx, preview)?;
        }
        if stale {
            let mut result = CatalogReviewCommit {
                stale: true,
                ..Default::default()
            };
            for preview in previews {
                let remote_source = RemoteSource {
                    endpoint_id: source_endpoint_id.to_owned(),
                    remote_id: preview.remote_music_id.clone(),
                };
                let (difference, updated) = adoption::compare_update(
                    &tx,
                    &preview.music_id,
                    &remote_source,
                    &preview.incoming,
                    &preview.known_empty_groups,
                )?;
                result.differences.extend(difference);
                result.updated_metas.extend(updated);
            }
            tx.commit()?;
            return Ok(result);
        }
        let mut choices = BTreeMap::new();
        if let CatalogUpdateDecision::Groups(selected) = decision {
            for choice in selected {
                ensure!(
                    previews.iter().any(|p| p.remote_music_id == choice.remote_music_id
                        && p.groups.iter().any(|g| g.group == choice.group)),
                    "choice is absent from current review"
                );
                ensure!(
                    choices
                        .insert((choice.remote_music_id.clone(), choice.group), choice.accept)
                        .is_none(),
                    "duplicate catalog group choice"
                );
            }
        }
        let mut result = CatalogReviewCommit::default();
        for preview in previews {
            let mut remaining = preview.clone();
            remaining.groups.clear();
            for group in &preview.groups {
                let accept = match decision {
                    CatalogUpdateDecision::Groups(_) => {
                        choices.get(&(preview.remote_music_id.clone(), group.group)).copied()
                    }
                    CatalogUpdateDecision::AcceptRemaining => Some(!group.protected),
                    CatalogUpdateDecision::KeepRemaining => Some(false),
                };
                let Some(accept) = accept else {
                    remaining.groups.push(group.clone());
                    continue;
                };
                result.updated_metas.extend(adoption::commit_choice(
                    &tx,
                    preview,
                    source_endpoint_id,
                    group.group,
                    accept,
                )?);
                if accept {
                    result.counts.accepted_groups += 1;
                } else if group.protected {
                    result.counts.protected_groups += 1;
                } else {
                    result.counts.kept_groups += 1;
                }
            }
            if !remaining.groups.is_empty() {
                result.differences.push(remaining);
            }
        }
        tx.commit()?;
        Ok(result)
    }
}

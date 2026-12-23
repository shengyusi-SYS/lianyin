use super::super::resource;
use super::*;
use crate::db::{RemoteMusicLocalizationInput, RemoteMusicLocalizationResult};
use anyhow::ensure;
use std::time::Instant;

const REMOTE_LOCALIZATION_SLOW_THRESHOLD_MS: u64 = 500;
const SQLITE_QUERY_CHUNK: usize = 900;

macro_rules! emit_remote_music_localization_completion {
    ($level:expr, $stats:expr, $succeeded:expr) => {
        tracing::event!(
            $level,
            input_count = $stats.input_count,
            alias_match_count = $stats.alias_match_count,
            new_identity_count = $stats.new_identity_count,
            no_op_count = $stats.no_op_count,
            alias_only_write_count = $stats.alias_only_write_count,
            metadata_write_count = $stats.metadata_write_count,
            new_write_count = $stats.new_write_count,
            commit_count = u8::from($stats.committed),
            rollback_count = u8::from($stats.transaction_started && !$stats.committed),
            elapsed_ms = $stats.elapsed_ms(),
            succeeded = $succeeded,
            "remote music localization batch finished"
        );
    };
}

struct RemoteMusicLocalizationStats {
    started_at: Instant,
    input_count: usize,
    alias_match_count: usize,
    new_identity_count: usize,
    no_op_count: usize,
    alias_only_write_count: usize,
    metadata_write_count: usize,
    new_write_count: usize,
    transaction_started: bool,
    committed: bool,
    succeeded: bool,
}

impl RemoteMusicLocalizationStats {
    fn new(input_count: usize) -> Self {
        Self {
            started_at: Instant::now(),
            input_count,
            alias_match_count: 0,
            new_identity_count: 0,
            no_op_count: 0,
            alias_only_write_count: 0,
            metadata_write_count: 0,
            new_write_count: 0,
            transaction_started: false,
            committed: false,
            succeeded: false,
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    fn emit_completion(&self) {
        if !self.succeeded {
            emit_remote_music_localization_completion!(tracing::Level::WARN, self, false);
        } else if self.elapsed_ms() >= REMOTE_LOCALIZATION_SLOW_THRESHOLD_MS {
            emit_remote_music_localization_completion!(tracing::Level::INFO, self, true);
        } else {
            emit_remote_music_localization_completion!(tracing::Level::DEBUG, self, true);
        }
    }
}

impl Drop for RemoteMusicLocalizationStats {
    fn drop(&mut self) {
        self.emit_completion();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteMusicChange {
    NoChange,
    AliasOnly,
    Metadata { search_changed: bool },
}

struct PreparedRemoteMusicInput {
    input: RemoteMusicLocalizationInput,
    aliases: Vec<RemoteSource>,
    artists_json: String,
    norm: MusicNormFields,
    search_keys: MusicSearchKeyFields,
}

#[derive(Debug)]
struct ExistingRemoteMusicRow {
    meta: MusicMeta,
    aliases: Vec<RemoteSource>,
}

fn aliases_for_input(endpoint_id: &str, input: &RemoteMusicLocalizationInput) -> Vec<RemoteSource> {
    let mut aliases = vec![RemoteSource {
        endpoint_id: endpoint_id.to_string(),
        remote_id: input.requested_music_id.clone(),
    }];
    if input.resolved_music_id != input.requested_music_id {
        aliases.push(RemoteSource {
            endpoint_id: endpoint_id.to_string(),
            remote_id: input.resolved_music_id.clone(),
        });
    }
    aliases
}

fn promote_remote_aliases(existing: &[RemoteSource], promoted: &[RemoteSource]) -> Vec<RemoteSource> {
    let mut merged = Vec::with_capacity(existing.len().saturating_add(promoted.len()));
    for source in promoted.iter().chain(existing) {
        if !merged.contains(source) {
            merged.push(source.clone());
        }
    }
    merged.truncate(resource::REMOTE_SOURCE_PROJECTION_LIMIT);
    merged
}

fn classify_remote_music_change(
    current: &ExistingRemoteMusicRow,
    incoming: &MusicMeta,
    final_aliases: &[RemoteSource],
) -> RemoteMusicChange {
    let aliases_changed = current.aliases != final_aliases;
    let metadata_changed = current.meta.cover_hash != incoming.cover_hash
        || current.meta.album_cover_hash != incoming.album_cover_hash
        || current.meta.file_name != incoming.file_name
        || current.meta.title != incoming.title
        || current.meta.artist != incoming.artist
        || current.meta.artist_credit != incoming.artist_credit
        || current.meta.release != incoming.release
        || current.meta.artists != incoming.artists
        || current.meta.album != incoming.album
        || current.meta.album_artist != incoming.album_artist
        || current.meta.quality != incoming.quality
        || current.meta.size != incoming.size
        || current.meta.duration_ms != incoming.duration_ms
        || current.meta.source != incoming.source
        || current.meta.track_number != incoming.track_number
        || current.meta.disc_number != incoming.disc_number
        || current.meta.year != incoming.year
        || current.meta.genre != incoming.genre
        || current.meta.artist_letter != incoming.artist_letter;
    if !metadata_changed {
        return if aliases_changed {
            RemoteMusicChange::AliasOnly
        } else {
            RemoteMusicChange::NoChange
        };
    }

    RemoteMusicChange::Metadata {
        search_changed: current.meta.title != incoming.title
            || current.meta.artists != incoming.artists
            || current.meta.artist_credit != incoming.artist_credit
            || current.meta.artist != incoming.artist
            || current.meta.album != incoming.album
            || current.meta.album_artist != incoming.album_artist,
    }
}

fn insert_unique_alias_mapping(
    mappings: &mut HashMap<String, MusicId>,
    remote_id: &str,
    local_id: &MusicId,
) -> Result<()> {
    if let Some(existing) = mappings.get(remote_id) {
        ensure!(
            existing == local_id,
            "remote alias resolves to multiple local music identities"
        );
    } else {
        mappings.insert(remote_id.to_string(), local_id.clone());
    }
    Ok(())
}

fn resolve_planned_local_identity(
    input: &RemoteMusicLocalizationInput,
    alias_to_local: &HashMap<String, MusicId>,
) -> Result<Option<MusicId>> {
    let requested = alias_to_local.get(input.requested_music_id.as_str());
    let resolved = alias_to_local.get(input.resolved_music_id.as_str());
    if let (Some(requested), Some(resolved)) = (requested, resolved) {
        ensure!(
            requested == resolved || input.meta.content_key.is_some(),
            "requested and resolved aliases map to different local music identities"
        );
    }
    let alias_identity = requested.or(resolved);
    Ok(alias_identity.cloned())
}

fn update_remote_music_metadata_in_tx(
    tx: &Transaction<'_>,
    local_id: &MusicId,
    input: &PreparedRemoteMusicInput,
    search_changed: bool,
) -> Result<()> {
    let meta = &input.input.meta;
    if !search_changed {
        tx.execute(
            "UPDATE music SET hash = ?1, cover_hash = ?2, album_cover_hash = ?3, title = ?4, artist = ?5, artists = ?6, \
                    album = ?7, album_artist = ?8, quality = ?9, size = ?10, duration_ms = ?11, source = ?12, \
                    track_number = ?13, disc_number = ?14, year = ?15, genre = ?16, artist_letter = ?17, \
                    file_name = ?19 WHERE id = ?18",
            params![
                &meta.hash,
                &meta.cover_hash,
                &meta.album_cover_hash,
                &meta.title,
                &meta.artist,
                &input.artists_json,
                &meta.album,
                &meta.album_artist,
                &meta.quality,
                meta.size as i64,
                meta.duration_ms as i64,
                &meta.source,
                meta.track_number as i64,
                meta.disc_number as i64,
                meta.year as i64,
                &meta.genre,
                &meta.artist_letter,
                local_id,
                &meta.file_name,
            ],
        )?;
        return Ok(());
    }

    let norm = &input.norm;
    let keys = &input.search_keys;
    tx.execute(
        "UPDATE music SET hash = ?1, cover_hash = ?2, album_cover_hash = ?3, title = ?4, artist = ?5, artists = ?6, \
                album = ?7, album_artist = ?8, quality = ?9, size = ?10, duration_ms = ?11, source = ?12, \
                track_number = ?13, disc_number = ?14, year = ?15, genre = ?16, artist_letter = ?17, \
                title_norm = ?18, artist_norm = ?19, album_norm = ?20, album_artist_norm = ?21, \
                title_exact_key = ?22, artist_exact_key = ?23, album_exact_key = ?24, album_artist_exact_key = ?25, \
                title_sort_key = ?26, title_script_bucket = ?27, title_script_local_key = ?28, \
                artist_sort_key = ?29, artist_script_bucket = ?30, artist_script_local_key = ?31, \
                album_sort_key = ?32, album_script_bucket = ?33, album_script_local_key = ?34, \
                album_artist_sort_key = ?35, album_artist_script_bucket = ?36, album_artist_script_local_key = ?37, file_name = ?39 , title_original = ?40, artist_original = ?41, album_original = ?42, album_artist_original = ?43 \
         WHERE id = ?38",
        params![
            &meta.hash,
            &meta.cover_hash,
            &meta.album_cover_hash,
            &meta.title,
            &meta.artist,
            &input.artists_json,
            &meta.album,
            &meta.album_artist,
            &meta.quality,
            meta.size as i64,
            meta.duration_ms as i64,
            &meta.source,
            meta.track_number as i64,
            meta.disc_number as i64,
            meta.year as i64,
            &meta.genre,
            &meta.artist_letter,
            &norm.title,
            &norm.artist,
            &norm.album,
            &norm.album_artist,
            &keys.title_exact,
            &keys.artist_exact,
            &keys.album_exact,
            &keys.album_artist_exact,
            &keys.title_sort,
            keys.title_script_bucket,
            &keys.title_script_local_key,
            &keys.artist_sort,
            keys.artist_script_bucket,
            &keys.artist_script_local_key,
            &keys.album_sort,
            keys.album_script_bucket,
            &keys.album_script_local_key,
            &keys.album_artist_sort,
            keys.album_artist_script_bucket,
            &keys.album_artist_script_local_key,
            local_id,
            &meta.file_name,
            &norm.title_original,
            &norm.artist_original,
            &norm.album_original,
            &norm.album_artist_original,
        ],
    )?;
    Ok(())
}

fn parse_origin_endpoints_json(origin_endpoints_json: &str, row_context: &str) -> Result<Vec<RemoteSource>> {
    serde_json::from_str(origin_endpoints_json)
        .map_err(|error| anyhow!("failed to parse origin_endpoints for {row_context}: {error}"))
}

impl SqliteStore {
    /// 更新音乐刮削状态
    pub fn update_music_scrape_status(&self, music_id: &str, status: &ScrapeStatus) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute(
            "UPDATE music SET scrape_status = ?1 WHERE id = ?2",
            params![status.to_sql_str(), music_id],
        )?;
        Ok(())
    }

    /// 获取待刮削的音乐列表
    pub fn get_pending_scrape_music(&self, limit: usize) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn
            .prepare_cached("SELECT id, local_path FROM music WHERE scrape_status = 'pending' ORDER BY id LIMIT ?1")?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok(rows)
    }

    /// 重扫保留已有元数据；正在解析的任务只重绑库，不重复入队。
    pub(crate) fn requeue_music_metadata_for_scan(&self, music_id: &MusicId, library_id: Option<&str>) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        // Keep the claim until the old reader exits. If it already read a
        // sidecar, its settlement requeues the new observation. Existing
        // digests remain valid because the audio version has not changed.
        tx.execute(
            "UPDATE music_resource_instance SET observation_revision=observation_revision+1, \
             hash_state=CASE WHEN hash_state='in_progress' THEN 'pending' ELSE hash_state END \
             WHERE music_id=?1 AND source_retired=0 AND availability IN ('unknown','available') \
             AND EXISTS(SELECT 1 FROM music WHERE id=?1 AND scrape_status='in_progress')",
            [music_id],
        )?;
        tx.execute(
            "UPDATE music SET library_id = ?2, scrape_status = CASE WHEN scrape_status = 'in_progress' THEN scrape_status ELSE 'pending' END WHERE id = ?1",
            params![music_id, library_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 将有可读本地资源的待处理／失败条目提升优先级，保留已有领取互斥。
    pub fn request_scrape_priority(&self, music_ids: &[MusicId]) -> Result<Vec<String>> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut changed_music_ids = Vec::new();
        for id in music_ids {
            let changed_id = tx
                .query_row(
                    "UPDATE music SET scrape_status = 'high_priority' \
                     WHERE id = ?1 AND scrape_status IN ('pending', 'failed') \
                     AND EXISTS(SELECT 1 FROM music_resource_instance r WHERE r.music_id = music.id AND r.source_retired=0 AND r.availability IN ('unknown', 'available')) \
                     RETURNING id",
                    params![id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(changed_id) = changed_id {
                changed_music_ids.push(changed_id);
            }
        }
        tx.commit()?;
        Ok(changed_music_ids)
    }

    /// 恢复本地资源的遗留领取：仍可读时重排队，仅缺失时结算失败，保留采用资料。
    pub fn reset_in_progress_scrape(&self) -> Result<usize> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let affected = tx.execute(
            "UPDATE music SET scrape_status = CASE WHEN EXISTS( \
                 SELECT 1 FROM music_resource_instance r WHERE r.music_id = music.id AND r.source_retired=0 AND r.availability IN ('unknown', 'available') \
             ) THEN 'pending' ELSE 'failed' END WHERE scrape_status = 'in_progress'",
            [],
        )?;
        tx.execute("DELETE FROM local_metadata_claim", [])?;
        tx.commit()?;
        Ok(affected)
    }

    /// 纯目录记录不阻塞文件刮削；已领取的缺失资源仍须先结算，才能发布完成。
    pub fn is_scrape_queue_empty(&self) -> Result<bool> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let empty: bool = conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM unfinished_local_metadata)",
            [],
            |row| row.get(0),
        )?;
        Ok(empty)
    }

    /// 按远端 endpoint_id + remote_id 批量查找本地 music ID
    pub fn get_local_ids_by_remote_ids(
        &self,
        endpoint_id: &str,
        remote_ids: &[&str],
    ) -> Result<HashMap<String, MusicId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        resource::remote_identities_in_conn(&conn, endpoint_id, remote_ids)
    }

    // Synthetic test DB only: force a later write to fail after an earlier update.
    #[cfg(test)]
    pub(crate) fn abort_second_remote_metadata_update_for_test(&self) -> Result<()> {
        self.conn
            .lock()
            .map_err(|e| anyhow!("Lock error: {e}"))?
            .execute_batch(
                "CREATE TEMP TABLE metadata_update_fail_counter (value INTEGER NOT NULL);
             INSERT INTO metadata_update_fail_counter VALUES (0);
             CREATE TEMP TRIGGER fail_second_metadata_update BEFORE UPDATE OF title ON music BEGIN
                 UPDATE metadata_update_fail_counter SET value = value + 1;
                 SELECT CASE WHEN (SELECT value FROM metadata_update_fail_counter) = 2
                     THEN RAISE(ABORT, 'forced second metadata update failure') END;
             END;",
            )?;
        Ok(())
    }

    /// Localize a validated remote batch in one transaction and preserve slot order.
    #[tracing::instrument(name = "remote_music_localization_batch", level = "debug", skip_all)]
    pub fn localize_remote_music_batch(
        &self,
        endpoint_id: &str,
        inputs: &[RemoteMusicLocalizationInput],
    ) -> Result<RemoteMusicLocalizationResult> {
        self.with_localized_remote_musics(endpoint_id, inputs, |_| Ok(()), |_, _| Ok(()))
            .map(|(result, ())| result)
    }

    pub(in crate::db::sqlite_store) fn with_localized_remote_musics<T>(
        &self,
        endpoint_id: &str,
        inputs: &[RemoteMusicLocalizationInput],
        validate_scope: impl FnOnce(&Transaction<'_>) -> Result<()>,
        finalize: impl FnOnce(&Transaction<'_>, &RemoteMusicLocalizationResult) -> Result<T>,
    ) -> Result<(RemoteMusicLocalizationResult, T)> {
        let mut stats = RemoteMusicLocalizationStats::new(inputs.len());
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        stats.transaction_started = true;
        validate_scope(&tx)?;
        let result = self.localize_remote_musics_core_in_tx(&tx, endpoint_id, inputs, &mut stats)?;
        let committed = finalize(&tx, &result)?;
        tx.commit()?;
        stats.committed = true;
        stats.succeeded = true;
        Ok((result, committed))
    }

    /// The caller owns commit/rollback; this method never locks the connection.
    pub(in crate::db::sqlite_store) fn localize_remote_musics_in_tx(
        &self,
        tx: &Transaction<'_>,
        endpoint_id: &str,
        inputs: &[RemoteMusicLocalizationInput],
    ) -> Result<RemoteMusicLocalizationResult> {
        let mut stats = RemoteMusicLocalizationStats::new(inputs.len());
        let result = self.localize_remote_musics_core_in_tx(tx, endpoint_id, inputs, &mut stats)?;
        stats.succeeded = true;
        Ok(result)
    }

    fn localize_remote_musics_core_in_tx(
        &self,
        tx: &Transaction<'_>,
        endpoint_id: &str,
        inputs: &[RemoteMusicLocalizationInput],
        stats: &mut RemoteMusicLocalizationStats,
    ) -> Result<RemoteMusicLocalizationResult> {
        let issuer = self.auth_public_key.to_string();
        let mut prepared = inputs
            .iter()
            .cloned()
            .map(|input| {
                ensure!(
                    input.meta.id == input.resolved_music_id,
                    "resolved music id does not match MusicMeta.id"
                );
                Ok(PreparedRemoteMusicInput {
                    aliases: aliases_for_input(endpoint_id, &input),
                    artists_json: serde_json::to_string(&input.meta.artists)?,
                    norm: MusicNormFields::from_meta(&input.meta),
                    search_keys: MusicSearchKeyFields::from_meta(&input.meta),
                    input,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let remote_ids = prepared
            .iter()
            .flat_map(|item| item.aliases.iter())
            .map(|source| source.remote_id.to_string())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let remote_ids = remote_ids.iter().map(String::as_str).collect::<Vec<_>>();
        let mut alias_to_local = resource::remote_identities_in_conn(tx, endpoint_id, &remote_ids)?;
        let initial_aliases = alias_to_local.clone();
        let mut key_adoptions = std::collections::BTreeMap::<MusicId, FileContentKey>::new();
        let mut readmissions = HashMap::<MusicId, (MusicId, MusicId)>::new();

        let mut identity_changed_ids = Vec::new();
        let mut stale_requested_ids = Vec::new();
        let mut fact_batch = if prepared.iter().any(|item| {
            !item.input.meta.resource_facts.is_empty() || !item.input.meta.resource_scope_updates.is_empty()
        }) {
            resource::continuity::RemoteFactBatch::load(
                tx,
                &prepared
                    .iter()
                    .flat_map(|item| item.aliases.iter())
                    .map(|source| (source.endpoint_id.clone(), source.remote_id.clone()))
                    .collect::<Vec<_>>(),
                &initial_aliases.values().cloned().collect::<Vec<_>>(),
                &prepared
                    .iter()
                    .flat_map(|item| {
                        item.input
                            .meta
                            .resource_facts
                            .iter()
                            .chain(item.input.meta.resource_scope_updates.iter())
                    })
                    .map(|fact| (fact.issuer.clone(), fact.scope.clone()))
                    .collect::<Vec<_>>(),
            )?
        } else {
            resource::continuity::RemoteFactBatch::default()
        };
        let mut local_music_ids = Vec::with_capacity(prepared.len());
        let mut slots_by_local = HashMap::<MusicId, Vec<usize>>::new();
        for (index, item) in prepared.iter_mut().enumerate() {
            let mut local_id = match resolve_planned_local_identity(&item.input, &alias_to_local)? {
                Some(local_id) => {
                    stats.alias_match_count += 1;
                    local_id
                }
                None => {
                    stats.new_identity_count += 1;
                    MusicId::new()
                }
            };
            let source = item.aliases[0].clone();
            let decision = resource::continuity::remote_decision(
                tx,
                &fact_batch,
                &local_id,
                &source,
                &item.input.meta.resource_facts,
                &issuer,
                item.input.meta.content_key.as_ref(),
            )?;
            if decision == resource::continuity::RemoteContinuity::Stale {
                stale_requested_ids.push(item.input.requested_music_id.clone());
                // The identity-bearing response is stale; this slot keeps its current catalog.
                item.input.meta = Self::music_file_detail_in_conn(tx, &local_id)?
                    .map(|current| current.meta)
                    .unwrap_or_default();
                // A first-seen contradictory response gets only a retryable alias,
                // never its unqualified key or companion facts.
                item.input.meta.id = item.input.resolved_music_id.clone();
                item.artists_json = serde_json::to_string(&item.input.meta.artists)?;
                item.norm = MusicNormFields::from_meta(&item.input.meta);
                item.search_keys = MusicSearchKeyFields::from_meta(&item.input.meta);
            } else {
                item.input.meta.resource_scope_updates =
                    fact_batch.accept(&item.input.meta.resource_scope_updates, &issuer);
                let facts = fact_batch.accept(&item.input.meta.resource_facts, &issuer);
                item.input.meta.resource_facts = facts;
                if decision == resource::continuity::RemoteContinuity::Continued {
                    identity_changed_ids.push(local_id.clone());
                    resource::continuity::withdraw_catalog_key(tx, &local_id)?;
                    // Every route carrying this same original instance retires its old bytes.
                    tx.execute("UPDATE music_source_locator SET content_algorithm=NULL,content_digest=NULL WHERE music_id IN (SELECT ?1 UNION ALL SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1)", [&local_id])?;
                } else if decision == resource::continuity::RemoteContinuity::Separate {
                    let previous = local_id.clone();
                    local_id = MusicId::new();
                    identity_changed_ids.extend([previous.clone(), local_id.clone()]);
                    readmissions.insert(item.input.requested_music_id.clone(), (previous, local_id.clone()));
                    stats.new_identity_count += 1;
                    tx.execute("UPDATE music_source_locator SET content_algorithm=NULL,content_digest=NULL WHERE endpoint_id=?1 AND remote_music_id=?2",params![source.endpoint_id,source.remote_id])?;
                }
            }
            if let Some(key) = &item.input.meta.content_key {
                let source = &item.aliases[0];
                let previous_key = resource::remote_locator_key_in_conn(tx, source)?;
                ensure!(
                    previous_key.as_ref().is_none_or(|previous| previous == key),
                    "remote locator changed its confirmed complete file identity"
                );
                let catalog_key = key_adoptions
                    .get(&local_id)
                    .cloned()
                    .or(resource::content_key_in_conn(tx, &local_id)?);
                let restored_from_borrowing = item.input.requested_music_id == item.input.resolved_music_id
                    && resource::remote_metadata_target_in_conn(tx, source)?
                        .as_ref()
                        .is_some_and(|previous| previous != &item.input.requested_music_id);
                let already_readmitted = readmissions.contains_key(&item.input.requested_music_id);
                let readmitted = !already_readmitted
                    && (catalog_key.as_ref().is_some_and(|previous| previous != key)
                        || (catalog_key.is_none() && restored_from_borrowing));
                if readmitted {
                    ensure!(
                        previous_key.is_none()
                            && item.input.requested_music_id == item.input.resolved_music_id
                            && initial_aliases.get(item.input.requested_music_id.as_str()) == Some(&local_id),
                        "remote key conflicts with an existing catalog identity"
                    );
                    let previous = local_id;
                    local_id = MusicId::new();
                    readmissions.insert(item.input.requested_music_id.clone(), (previous, local_id.clone()));
                    stats.new_identity_count += 1;
                } else if !already_readmitted {
                    // Explicit complete evidence can join aliases admitted in
                    // earlier batches. It never merges two distinct keys.
                    for alias in &item.aliases {
                        if let Some(id) = alias_to_local.get(alias.remote_id.as_str()) {
                            let existing_key = key_adoptions
                                .get(id)
                                .cloned()
                                .or(resource::content_key_in_conn(tx, id)?);
                            ensure!(
                                existing_key.as_ref().is_none_or(|existing| existing == key),
                                "requested/resolved aliases have distinct file identities"
                            );
                            key_adoptions.insert(id.clone(), key.clone());
                        }
                    }
                }
                if let Some(previous) = key_adoptions.insert(local_id.clone(), key.clone()) {
                    ensure!(
                        &previous == key,
                        "batch assigns distinct file identities to one catalog"
                    );
                }
            }
            for alias in &item.aliases {
                if item.input.meta.content_key.is_some() || readmissions.contains_key(&item.input.requested_music_id) {
                    alias_to_local.insert(alias.remote_id.to_string(), local_id.clone());
                } else {
                    insert_unique_alias_mapping(&mut alias_to_local, alias.remote_id.as_str(), &local_id)?;
                }
            }
            slots_by_local.entry(local_id.clone()).or_default().push(index);
            local_music_ids.push(local_id);
        }

        let candidate_ids = slots_by_local.keys().cloned().collect::<Vec<_>>();
        let mut existing_rows = HashMap::<MusicId, ExistingRemoteMusicRow>::new();
        for batch in candidate_ids.chunks(SQLITE_QUERY_CHUNK) {
            let placeholders = vec!["?"; batch.len()].join(",");
            let query = format!(
                "SELECT id, hash, cover_hash, album_cover_hash, title, artist, artists, album, album_artist, \
                        quality, size, duration_ms, source, track_number, disc_number, year, genre, artist_letter, \
                        origin_type, origin_endpoints, file_name, artist_credit, release_evidence, {content_digest} \
                 FROM music m WHERE id IN ({placeholders})",
                content_digest = content_digest_sql!("m.id")
            );
            let mut statement = tx.prepare(&query)?;
            let mut rows = statement.query(rusqlite::params_from_iter(batch))?;
            while let Some(row) = rows.next()? {
                let local_id: MusicId = row.get(0)?;
                let artists_json: String = row.get(6)?;
                let aliases_json: String = row.get(19)?;
                let artists = serde_json::from_str(&artists_json)
                    .map_err(|error| anyhow!("failed to parse artists for {local_id}: {error}"))?;
                let aliases = parse_origin_endpoints_json(&aliases_json, local_id.as_str())?;
                let origin_type: String = row.get(18)?;
                existing_rows.insert(
                    local_id.clone(),
                    ExistingRemoteMusicRow {
                        meta: MusicMeta {
                            resource_facts: Vec::new(),
                            resource_scope_updates: Vec::new(),
                            selection: None,
                            position_sources: None,
                            id: local_id,
                            hash: row.get(1)?,
                            content_key: content_key_from_row(row)?,
                            cover_hash: row.get(2)?,
                            album_cover_hash: row.get(3)?,
                            title: row.get(4)?,
                            artist: row.get(5)?,
                            artists,
                            artist_credit: serde_json::from_str(&row.get::<_, String>("artist_credit")?)?,
                            release: serde_json::from_str(&row.get::<_, String>("release_evidence")?)?,
                            album: row.get(7)?,
                            album_artist: row.get(8)?,
                            quality: row.get(9)?,
                            size: row.get::<_, i64>(10)? as u64,
                            duration_ms: row.get::<_, i64>(11)? as u32,
                            source: row.get(12)?,
                            track_number: row.get::<_, i64>(13)? as u32,
                            disc_number: row.get::<_, i64>(14)? as u32,
                            year: row.get::<_, i64>(15)? as u16,
                            genre: row.get(16)?,
                            artist_letter: row.get(17)?,
                            origin_type: origin_type.clone(),
                            file_name: row.get(20)?,
                        },
                        aliases,
                    },
                );
            }
        }

        let mut updated_ids = Vec::new();
        for (local_id, slot_indices) in slots_by_local {
            let final_index = *slot_indices.last().expect("planned identity has slots");
            if let Some(current) = existing_rows.get(&local_id) {
                if prepared[final_index].input.meta.file_name.is_empty() {
                    prepared[final_index].input.meta.file_name = current.meta.file_name.clone();
                }
            }
            let mut final_aliases = existing_rows
                .get(&local_id)
                .map(|row| row.aliases.clone())
                .unwrap_or_default();
            for &index in &slot_indices {
                final_aliases = promote_remote_aliases(&final_aliases, &prepared[index].aliases);
            }
            let final_input = &mut prepared[final_index];
            if let Some(current) = existing_rows.get(&local_id) {
                // Complete byte identity and metadata adoption are independent.
                // Incidental browse/search responses only fill compatible gaps.
                final_input.input.meta = super::adoption::adopt_remote_meta(
                    tx,
                    &current.meta,
                    &final_input.input.meta,
                    &final_input.aliases[0],
                )?;
                final_input.artists_json = serde_json::to_string(&final_input.input.meta.artists)?;
                final_input.norm = MusicNormFields::from_meta(&final_input.input.meta);
                final_input.search_keys = MusicSearchKeyFields::from_meta(&final_input.input.meta);
                let change = classify_remote_music_change(current, &final_input.input.meta, &final_aliases);
                match change {
                    RemoteMusicChange::NoChange => stats.no_op_count += 1,
                    RemoteMusicChange::AliasOnly => {
                        stats.alias_only_write_count += 1;
                    }
                    RemoteMusicChange::Metadata { search_changed } => {
                        update_remote_music_metadata_in_tx(tx, &local_id, final_input, search_changed)?;
                        let mut adopted_meta = final_input.input.meta.clone();
                        adopted_meta.id = local_id.clone();
                        super::super::catalog::adopted_groups(
                            tx,
                            &current.meta,
                            &adopted_meta,
                            &format!("remote:{endpoint_id}"),
                        )?;
                        super::super::catalog::save_evidence(tx, &adopted_meta)?;
                        updated_ids.push(local_id.clone());
                        stats.metadata_write_count += 1;
                    }
                }
            } else {
                let mut music = Music {
                    meta: final_input.input.meta.clone(),
                    ..Default::default()
                };
                music.meta.id = local_id.clone();
                music.private.origin = MusicOrigin::Remote {
                    // Sources are installed after the exact identity phase.
                    endpoints: Vec::new(),
                };
                music.private.scrape_status = ScrapeStatus::Completed;
                Self::upsert_music_row(tx, &music)?;
                for group in ["artist", "release"] {
                    super::super::catalog::install_basis(tx, &music.meta, &format!("remote:{endpoint_id}"), group)?;
                }
                super::super::catalog::save_evidence(tx, &music.meta)?;
                super::adoption::initialize(tx, &music, false, false)?;
                updated_ids.push(local_id.clone());
                stats.new_write_count += 1;
            }
        }

        let mut redirects = Vec::new();
        let mut projection_ids = BTreeSet::new();
        for (id, key) in &key_adoptions {
            let previous_key = resource::content_key_in_conn(tx, id)?;
            let effective = resource::adopt_catalog_key_in_tx(tx, id, key, &mut redirects)?;
            if previous_key.as_ref() != Some(key) || &effective != id {
                updated_ids.extend([id.clone(), effective.clone()]);
            }
            projection_ids.extend([id.clone(), effective]);
        }
        for (remote_id, (previous, next)) in readmissions {
            let previous = resource::resolve_identity_in_conn(tx, &previous)?
                .ok_or_else(|| anyhow!("previous catalog identity disappeared"))?;
            let effective = resource::resolve_identity_in_conn(tx, &next)?
                .ok_or_else(|| anyhow!("re-admitted identity disappeared"))?;
            // Only this changed source is rebound; other copies and saved references stay put.
            tx.execute(
                "UPDATE music_remote_alias SET music_id=?3 WHERE endpoint_id=?1 AND remote_music_id=?2",
                params![endpoint_id, remote_id, effective],
            )?;
            tx.execute("UPDATE music_source_locator SET music_id=?3,content_algorithm=NULL,content_digest=NULL WHERE endpoint_id=?1 AND remote_music_id=?2",params![endpoint_id,remote_id,effective])?;
            projection_ids.extend([previous, effective]);
        }
        fact_batch.flush(tx)?;
        // Register sources only after the batch's identity merges. Return slots
        // are resolved after all merges, so no intermediate ID escapes.
        let mut preferred_sources = HashMap::<MusicId, Vec<RemoteSource>>::new();
        let mut admitted = Vec::with_capacity(inputs.len());
        let mut positions = super::super::catalog::positions::Changes::default();
        for (index, item) in prepared.iter().enumerate() {
            let effective = resource::resolve_identity_in_conn(tx, &local_music_ids[index])?
                .ok_or_else(|| anyhow!("localized identity disappeared"))?;
            for source in &item.aliases {
                resource::register_remote_source(tx, &effective, source)?;
            }
            resource::record_remote_metadata_resolution(tx, &item.aliases[0], &item.input.resolved_music_id)?;
            if !stale_requested_ids.contains(&item.input.requested_music_id) {
                let current = fact_batch.current(&item.input.meta.resource_facts);
                // The slots reference immutable inputs. The final prepared
                // slot has already been changed by display field adoption.
                let original = &inputs[index].meta;
                if !original.resource_facts.iter().any(|fact| {
                    current.iter().any(|accepted| {
                        accepted.issuer == fact.issuer
                            && accepted.scope == fact.scope
                            && accepted.revision > fact.revision
                    })
                }) {
                    admitted.extend(
                        super::super::catalog::positions::remote(
                            tx,
                            &mut positions,
                            &local_music_ids[index],
                            &item.aliases[0],
                            original,
                            &issuer,
                        )?
                        .into_iter()
                        .map(|id| (index, id)),
                    );
                }
                resource::continuity::save_remote_facts(tx, &item.aliases[0], &current)?;
                resource::continuity::save_remote_scope_updates(
                    tx,
                    &item.aliases[0],
                    &fact_batch.current(&item.input.meta.resource_scope_updates),
                )?;
            }
            if let Some(key) = &item.input.meta.content_key {
                resource::confirm_remote_locator_key(tx, &item.aliases[0], key)?;
            }
            let preferred = preferred_sources.entry(effective.clone()).or_default();
            *preferred = promote_remote_aliases(preferred, &item.aliases);
            projection_ids.insert(effective.clone());
            local_music_ids[index] = effective;
        }
        positions.finish(tx)?;
        for id in projection_ids {
            // Install each final preference once, including retiring a source
            // from the catalog it previously borrowed for display metadata.
            resource::refresh_remote_source_projection(tx, &id, preferred_sources.get(&id).map_or(&[], Vec::as_slice))?;
        }
        updated_ids.extend(identity_changed_ids);
        updated_ids.extend(redirects.iter().map(|redirect| redirect.previous_id.clone()));
        updated_ids.sort();
        updated_ids.dedup();

        let updated_metas = {
            let mut statement = tx.prepare(&format!("SELECT {META_COLUMNS} FROM music m WHERE m.id = ?1"))?;
            updated_ids
                .iter()
                .map(|id| statement.query_row(params![id], row_to_music_meta))
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(RemoteMusicLocalizationResult {
            admitted,
            stale_requested_ids,
            local_music_ids,
            updated_metas,
            identity_redirects: redirects,
        })
    }

    /// Compatibility entry for remote callers that only carry resolved IDs.
    pub fn dedup_from_meta(&self, items: &[MusicMeta], endpoint_id: &str) -> Result<()> {
        let inputs = items
            .iter()
            .cloned()
            .map(|meta| RemoteMusicLocalizationInput {
                requested_music_id: meta.id.clone(),
                resolved_music_id: meta.id.clone(),
                meta,
            })
            .collect::<Vec<_>>();
        self.localize_remote_music_batch(endpoint_id, &inputs).map(|_| ())
    }

    /// 根据 cover_hash 批量查找远端来源端点
    pub fn find_endpoints_for_covers(&self, cover_hashes: &[String]) -> Result<HashMap<String, RemoteSource>> {
        if cover_hashes.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut result = HashMap::new();
        for batch in cover_hashes.chunks(999) {
            let placeholders = vec!["?"; batch.len()].join(",");
            let query = format!(
                "SELECT cover_hash, origin_endpoints FROM music \
                 WHERE cover_hash IN ({placeholders}) AND origin_type = 'Remote' \
                   AND origin_endpoints != '[]' AND origin_endpoints != ''"
            );
            let mut stmt = conn.prepare_cached(&query)?;
            let mut rows = stmt.query(rusqlite::params_from_iter(batch))?;
            while let Some(row) = rows.next()? {
                let hash: String = row.get(0)?;
                if result.contains_key(&hash) {
                    continue;
                }
                let endpoints_json: String = row.get(1)?;
                let endpoints = parse_origin_endpoints_json(&endpoints_json, &hash)?;
                if let Some(source) = endpoints.into_iter().next() {
                    result.insert(hash, source);
                }
            }
        }
        Ok(result)
    }

    /// 根据 cover_hash 批量查找本地音乐 ID
    pub fn find_local_music_ids_by_cover_hashes(&self, cover_hashes: &[String]) -> Result<Vec<String>> {
        if cover_hashes.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut result = Vec::new();
        for batch in cover_hashes.chunks(999) {
            let placeholders = vec!["?"; batch.len()].join(",");
            let query = format!(
                "SELECT id FROM music \
                 WHERE cover_hash IN ({placeholders}) AND origin_type = 'Local' AND scrape_status = 'completed'"
            );
            let mut stmt = conn.prepare_cached(&query)?;
            let mut rows = stmt.query(rusqlite::params_from_iter(batch))?;
            while let Some(row) = rows.next()? {
                result.push(row.get::<_, String>(0)?);
            }
        }
        Ok(result)
    }

    /// 批量将音乐的 scrape_status 从 completed 回退为 pending
    pub fn reset_scrape_status_to_pending(&self, music_ids: &[String]) -> Result<Vec<String>> {
        if music_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut changed_music_ids = Vec::new();
        for batch in music_ids.chunks(999) {
            let placeholders = vec!["?"; batch.len()].join(",");
            let sql = format!(
                "UPDATE music SET scrape_status = 'pending' \
                 WHERE id IN ({placeholders}) AND origin_type = 'Local' AND scrape_status = 'completed' RETURNING id"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(batch), |row| row.get::<_, String>(0))?;
            changed_music_ids.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
        }
        Ok(changed_music_ids)
    }

    /// 将指定根库子树内失败的本地音乐统一回退为 pending
    pub fn reset_failed_scrape_status_in_root(&self, root_library_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare_cached(
            "WITH RECURSIVE library_scope(id) AS ( \
                SELECT id FROM library WHERE id = ?1 \
                UNION ALL \
                SELECT child.id FROM library child \
                JOIN library_scope scope ON child.parent_id = scope.id \
            ) \
            UPDATE music SET scrape_status = 'pending' \
            WHERE origin_type = 'Local' AND scrape_status = 'failed' \
              AND library_id IN (SELECT id FROM library_scope) RETURNING id",
        )?;
        let rows = stmt.query_map(params![root_library_id], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }
}

pub(crate) struct RootScrapeCounts {
    pub total_count: u64,
    pub direct_count: u64,
    pub completed_count: u64,
    pub failed_count: u64,
    pub unfinished_count: u64,
}

pub(crate) fn get_root_scrape_counts(conn: &Connection, root_library_id: &str) -> Result<RootScrapeCounts> {
    let counts = conn.query_row(
        "WITH RECURSIVE library_scope(id) AS ( \
                SELECT id FROM library WHERE id = ?1 \
                UNION ALL \
                SELECT child.id FROM library child \
                JOIN library_scope scope ON child.parent_id = scope.id \
            ), current_members(music_id,direct) AS ( \
                SELECT COALESCE(route.effective_id,member.music_id), MAX(member.library_id=?1) \
                FROM catalog_library_scope member JOIN library_scope scope ON scope.id=member.library_id \
                LEFT JOIN music_identity_redirect route ON route.previous_id=member.music_id \
                GROUP BY COALESCE(route.effective_id,member.music_id) \
            ) \
            SELECT COUNT(*), COALESCE(SUM(current.direct),0), \
                COALESCE(SUM(m.scrape_status='completed'),0), COALESCE(SUM(m.scrape_status='failed'),0), \
                (SELECT COUNT(*) FROM unfinished_local_metadata work JOIN library_scope scope ON scope.id=work.library_id) \
            FROM current_members current JOIN music m ON m.id=current.music_id",
        params![root_library_id],
        |row| {
            Ok(RootScrapeCounts {
                total_count: row.get::<_, i64>(0)? as u64,
                direct_count: row.get::<_, i64>(1)? as u64,
                completed_count: row.get::<_, i64>(2)? as u64,
                failed_count: row.get::<_, i64>(3)? as u64,
                unfinished_count: row.get::<_, i64>(4)? as u64,
            })
        },
    )?;

    Ok(counts)
}

#[cfg(test)]
mod remote_music_localization_planner_tests {
    use super::*;

    fn source(endpoint: &str, remote_id: MusicId) -> RemoteSource {
        RemoteSource {
            endpoint_id: endpoint.to_string(),
            remote_id,
        }
    }

    fn row(origin_type: &str, aliases: Vec<RemoteSource>) -> ExistingRemoteMusicRow {
        ExistingRemoteMusicRow {
            meta: MusicMeta {
                id: MusicId::new(),
                hash: "hash-a".to_string(),
                cover_hash: "cover-a".to_string(),
                title: "title-a".to_string(),
                artist: "artist-a".to_string(),
                artists: vec!["artist-a".to_string()],
                album: "album-a".to_string(),
                album_artist: "artist-a".to_string(),
                origin_type: origin_type.to_string(),
                ..Default::default()
            },
            aliases,
        }
    }

    fn input(requested: MusicId, resolved: MusicId, hash: &str) -> RemoteMusicLocalizationInput {
        RemoteMusicLocalizationInput {
            requested_music_id: requested,
            resolved_music_id: resolved.clone(),
            meta: MusicMeta {
                id: resolved,
                hash: hash.to_string(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn remote_music_localization_identity_planner_handles_equal_alias_and_empty_hash_resolved_alias() {
        let remote_id = MusicId::new();
        let equal = input(remote_id.clone(), remote_id, "");
        assert_eq!(aliases_for_input("endpoint", &equal).len(), 1);

        let resolved = MusicId::new();
        let local_id = MusicId::new();
        let mut aliases = HashMap::new();
        aliases.insert(resolved.to_string(), local_id.clone());
        let empty_hash = input(MusicId::new(), resolved, "");
        assert_eq!(
            resolve_planned_local_identity(&empty_hash, &aliases).unwrap(),
            Some(local_id)
        );
    }

    #[test]
    fn remote_music_localization_identity_planner_rejects_conflicting_aliases() {
        let input = input(MusicId::new(), MusicId::new(), "same-tags");
        let mut aliases = HashMap::new();
        aliases.insert(input.requested_music_id.to_string(), MusicId::new());
        aliases.insert(input.resolved_music_id.to_string(), MusicId::new());
        assert!(resolve_planned_local_identity(&input, &aliases).is_err());
    }

    #[test]
    fn remote_music_localization_alias_planner_promotes_later_groups_and_truncates_stably() {
        let old = (0..16).map(|_| source("old", MusicId::new())).collect::<Vec<_>>();
        let requested_a = source("endpoint", MusicId::new());
        let resolved_a = source("endpoint", MusicId::new());
        let requested_b = source("endpoint", MusicId::new());
        let resolved_b = source("endpoint", MusicId::new());

        let after_a = promote_remote_aliases(&old, &[requested_a.clone(), resolved_a.clone()]);
        let after_b = promote_remote_aliases(&after_a, &[requested_b.clone(), resolved_b.clone()]);

        assert_eq!(after_b.len(), resource::REMOTE_SOURCE_PROJECTION_LIMIT);
        assert_eq!(after_b[0..4], [requested_b, resolved_b, requested_a, resolved_a]);
        assert_eq!(after_b[4..], old[..12]);

        let duplicate = source("duplicate", MusicId::new());
        assert_eq!(promote_remote_aliases(&[duplicate.clone(), duplicate], &[]).len(), 1);
    }

    #[test]
    fn remote_music_localization_change_planner_separates_alias_search_and_cover_changes() {
        let alias = source("endpoint", MusicId::new());
        let current = row("Remote", vec![alias.clone()]);
        assert_eq!(
            classify_remote_music_change(&current, &current.meta, std::slice::from_ref(&alias)),
            RemoteMusicChange::NoChange
        );

        let alias_only = source("endpoint", MusicId::new());
        assert_eq!(
            classify_remote_music_change(&current, &current.meta, &[alias_only]),
            RemoteMusicChange::AliasOnly
        );

        let mut artists_changed = current.meta.clone();
        artists_changed.artists.push("guest".to_string());
        assert_eq!(
            classify_remote_music_change(&current, &artists_changed, std::slice::from_ref(&alias)),
            RemoteMusicChange::Metadata { search_changed: true }
        );

        let mut title_changed = current.meta.clone();
        title_changed.title = "title-b".to_string();
        assert_eq!(
            classify_remote_music_change(&current, &title_changed, std::slice::from_ref(&alias)),
            RemoteMusicChange::Metadata { search_changed: true }
        );

        let mut cover_changed = current.meta.clone();
        cover_changed.cover_hash = "cover-b".to_string();
        assert_eq!(
            classify_remote_music_change(&current, &cover_changed, std::slice::from_ref(&alias)),
            RemoteMusicChange::Metadata { search_changed: false }
        );
    }

    #[test]
    fn remote_music_localization_change_planner_classifies_adopted_values_independently_of_origin() {
        let alias = source("endpoint", MusicId::new());
        let current = row("Local", vec![alias.clone()]);
        let mut incoming = current.meta.clone();
        incoming.hash = "remote-hash".to_string();
        incoming.title = "remote-title".to_string();

        assert_eq!(
            classify_remote_music_change(&current, &incoming, std::slice::from_ref(&alias)),
            RemoteMusicChange::Metadata { search_changed: true }
        );
    }
}

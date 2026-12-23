//! Auxiliary products reuse catalog adoption and concrete resource observations.
use super::{SqliteStore, lyrics::MusicLyricsRow};
use anyhow::{Result, anyhow, ensure};
use lianyin_share::structs::{
    music::{MusicId, MusicMeta},
    resource::{ResourceLocator, ResourceReadCandidate},
};
use rusqlite::{OptionalExtension, params};
use std::collections::HashSet;

impl SqliteStore {
    pub(crate) fn fill_remote_cover(
        &self,
        endpoint_id: &str,
        remote_music_id: &MusicId,
        hash: &str,
    ) -> Result<Option<MusicMeta>> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        let id: Option<MusicId> = tx
            .query_row(
                "SELECT music_id FROM music_source_locator WHERE endpoint_id=?1 AND remote_music_id=?2",
                params![endpoint_id, remote_music_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(id) = id else { return Ok(None) };
        let Some(id) = super::super::resource::resolve_identity_in_conn(&tx, &id)? else {
            return Ok(None);
        };
        let Some(before) = Self::music_file_detail_in_conn(&tx, &id)? else {
            return Ok(None);
        };
        if !before.meta.cover_hash.is_empty() {
            return Ok(None);
        }
        let after = super::adoption::fill_auxiliary_cover(&tx, &id, hash)?;
        tx.commit()?;
        Ok((before.meta.cover_hash != after.cover_hash).then_some(after))
    }

    pub(crate) fn music_ids_for_auxiliary_covers(&self, hashes: &[String]) -> Result<Vec<MusicId>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let mut ids = HashSet::new();
        let mut query = conn.prepare_cached("SELECT id FROM music WHERE cover_hash=?1 OR album_cover_hash=?1")?;
        for hash in hashes {
            ids.extend(
                query
                    .query_map([hash], |r| r.get::<_, MusicId>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
        Ok(ids.into_iter().collect())
    }

    pub(crate) fn protected_cover_hashes(&self, retain_referenced: bool) -> Result<HashSet<String>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        // Explicit uploads and frozen favorite snapshots are irreplaceable references.
        let mut hashes: HashSet<String> = conn.prepare_cached("SELECT cover FROM music_list UNION SELECT json_extract(source_data,'$.resolved_cover_hash_snapshot') FROM music_list WHERE source_data IS NOT NULL UNION SELECT json_extract(source,'$.resolved_cover_hash_snapshot') FROM library WHERE source IS NOT NULL")?
            .query_map([], |r| r.get::<_,Option<String>>(0))?.collect::<rusqlite::Result<Vec<_>>>()?.into_iter().flatten().filter(|h| !h.is_empty()).collect();
        if retain_referenced {
            // Reuse E09's retained-list and subscribed-favorite facts over every
            // member of an identity group; ordinary indexes and browse mirrors do not protect files.
            let sql = format!(
                "WITH groups AS (SELECT id AS root,id AS member FROM catalog_music UNION ALL SELECT effective_id,previous_id FROM music_identity_redirect), protected_roots AS (SELECT DISTINCT g.root FROM groups g WHERE EXISTS(SELECT 1 FROM list_music lm JOIN music_list ml ON ml.id=lm.list_id WHERE lm.music_id=g.member AND ((ml.kind='queue' AND (ml.source_type<>'remote_library_browse_mirror' OR ml.creator<>'')) OR (ml.kind='collection' AND (ml.is_visible=1 OR ml.source_type='explicit')))) OR EXISTS(SELECT 1 FROM catalog_library_scope scope JOIN library l ON l.id=scope.library_id WHERE scope.music_id=g.member AND json_extract(l.source,'$.mode')='Favorited' AND COALESCE(json_extract(l.source,'$.subscription_state'),'Subscribed')='Subscribed') OR {}), protected_music AS (SELECT m.cover_hash,m.album_cover_hash FROM music m JOIN groups g ON g.member=m.id JOIN protected_roots p ON p.root=g.root) SELECT cover_hash FROM protected_music UNION SELECT album_cover_hash FROM protected_music",
                super::adoption::CLEANUP_PROTECTED_MEMBER
            );
            hashes.extend(
                conn.prepare(&sql)?
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .filter(|h| !h.is_empty()),
            );
        }
        Ok(hashes)
    }

    pub(crate) fn commit_auxiliary(
        &self,
        candidate: &ResourceReadCandidate,
        cover_hash: Option<&str>,
        lyrics: Option<&MusicLyricsRow>,
    ) -> Result<Option<MusicMeta>> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        // Do not resolve a replacement into a different catalog after extraction.
        let current = super::super::resource::resolve_identity_in_conn(&tx, &candidate.music_id)?;
        ensure!(
            current.as_ref() == Some(&candidate.music_id),
            "auxiliary catalog changed"
        );
        let valid = match &candidate.locator {
            ResourceLocator::LocalFile { path } => {
                let observation = candidate.observation.ok_or_else(|| anyhow!("local auxiliary observation missing"))?;
                tx.query_row("SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE id=?1 AND music_id=?2 AND local_path=?3 AND observation_revision=?4 AND observed_size=?5 AND modified_ns IS ?6 AND source_retired=0 AND availability IN ('unknown','available'))", params![observation.instance_id, candidate.music_id, path, observation.revision as i64, observation.file_version.size as i64, observation.file_version.modified_ns.map(|n|n as i64)], |r| r.get::<_,bool>(0))?
            }
            ResourceLocator::External { instance_id, library_id } => tx.query_row("SELECT EXISTS(SELECT 1 FROM external_resource_instance e JOIN external_source_root r ON r.library_id=e.root_id WHERE e.id=?1 AND e.music_id=?2 AND e.root_id=?3 AND e.revision=?4 AND e.available=1)",params![instance_id,candidate.music_id,library_id,candidate.external_revision.map(|r|r as i64)],|r|r.get::<_,bool>(0))?,
            ResourceLocator::PeerMusic { .. } => true, // caller holds the existing permission epoch at commit
        };
        ensure!(valid, "auxiliary resource changed");
        let mut meta = cover_hash
            .map(|hash| super::adoption::fill_auxiliary_cover(&tx, &candidate.music_id, hash))
            .transpose()?;
        if let Some(row) = lyrics {
            // No-content/failed attempts never erase already adopted text.
            ensure!(row.music_id == candidate.music_id, "auxiliary lyrics owner mismatch");
            let changed = Self::read_music_lyrics_row_in_conn(&tx, &row.music_id)?.is_none_or(|old| {
                old.content_hash != row.content_hash || old.status() != row.status() || old.format != row.format
            });
            Self::upsert_music_lyrics_in_conn(&tx, row)?;
            if changed && meta.is_none() {
                meta = Self::music_file_detail_in_conn(&tx, &row.music_id)?.map(|music| music.meta);
            }
        }
        tx.commit()?;
        Ok(meta)
    }
}

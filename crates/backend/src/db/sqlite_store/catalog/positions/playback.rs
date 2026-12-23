//! Rank the host's own release positions without invoking a provider.
use super::*;
use crate::db::{PlaybackFile, PlaybackPosition};
use lianyin_share::structs::{
    music::MusicListEntryId,
    resource::{FileContentKey, FileDerivation},
};

impl SqliteStore {
    /// Resolve the occurrence before ranking any files. A representative
    /// within a known position is transient, never a new source binding.
    pub(crate) fn playback_position(
        &self,
        requested: &MusicId,
        entry: Option<&MusicListEntryId>,
    ) -> Result<Option<PlaybackPosition>> {
        let conn = self.query_connection("playback_position")?;
        let mut stmt = conn.prepare_cached(
            "WITH selected AS (
                SELECT a.id,a.position_id FROM catalog_reference r
                LEFT JOIN catalog_list_entry e ON e.entry_id=?2
                JOIN catalog_position_member a ON a.music_id=r.music_id AND a.position_id=COALESCE(e.track,r.track)
                WHERE r.raw_music_id=?1 AND r.basis IS NOT 'legacy' AND e.route_basis IS NOT 'legacy'
                  AND (e.entry_id IS NULL OR e.effective_id=r.music_id)
                ORDER BY a.id IS NOT COALESCE(e.member_id,r.member_id),a.id LIMIT 1)
             SELECT s.id,p.music_id,p.evidence,p.issuer,p.original_id,p.revision,
                    f.digest,d.lossy_source,d.upscaled,p.track_key IS NOT NULL OR p.tags_key IS NOT NULL
               FROM selected s JOIN catalog_position_member p ON p.position_id=s.position_id
               LEFT JOIN file_content_identity f ON f.music_id=p.music_id
               LEFT JOIN file_derivation d ON d.digest=f.digest AND d.algorithm=f.algorithm
               ORDER BY p.id<>s.id,p.id",
        )?;
        let mut rows = stmt.query(params![requested, entry])?;
        let mut group = None;
        let mut seen = BTreeSet::new();
        while let Some(row) = rows.next()? {
            let music_id: MusicId = row.get(1)?;
            if !seen.insert(music_id.clone()) {
                continue;
            }
            let mut basis: ResourceSourceBasis = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
            let issuer: String = row.get(3)?;
            basis.origin = Some(CatalogEntryOrigin {
                issuer: if issuer.is_empty() {
                    self.auth_public_key.to_string()
                } else {
                    issuer
                },
                entry: row.get(4)?,
                revision: u64::try_from(row.get::<_, i64>(5)?)?,
            });
            let key = row
                .get::<_, Option<String>>(6)?
                .as_deref()
                .map(FileContentKey::from_blake3_hex)
                .transpose()?;
            let derivation = FileDerivation {
                lossy_source: row.get(7)?,
                upscaled: row.get(8)?,
            };
            group
                .get_or_insert(PlaybackPosition {
                    member: row.get(0)?,
                    originals: Vec::new(),
                })
                .originals
                .push(PlaybackFile {
                    music_id,
                    basis,
                    key,
                    derivation,
                    can_match: row.get(9)?,
                });
        }
        Ok(group)
    }
}

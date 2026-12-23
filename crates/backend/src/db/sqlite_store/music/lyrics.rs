use anyhow::{Result, anyhow};
use lianyin_media::ParsedLyrics;
use lianyin_share::structs::{
    lyrics::{LyricsFormat, LyricsParseStatus, LyricsSource, LyricsStatus, MusicLyrics},
    music::MusicId,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::SqliteStore;
use std::collections::HashSet;

impl SqliteStore {
    /// Existing sidecar products participate in reconciliation even after the
    /// sidecar itself disappears. This is a projection, not another watch index.
    pub(crate) fn sidecar_lyrics_paths_under(&self, prefix: &str) -> Result<HashSet<String>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let mut statement = conn.prepare_cached(
            "SELECT DISTINCT sidecar_path FROM music_lyrics WHERE substr(sidecar_path,1,length(?1))=?1",
        )?;
        statement
            .query_map([prefix], |row| row.get(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()
            .map_err(Into::into)
    }

    // Synthetic DB fault for the handler's partial-success contract. SQL stays
    // with the storage owner, and the trigger disappears when the guard closes.
    #[cfg(test)]
    pub(crate) fn set_lyrics_insert_failure_for_test(&self, enabled: bool) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        conn.execute_batch(if enabled {
            "CREATE TEMP TRIGGER reject_refresh_lyrics BEFORE INSERT ON music_lyrics BEGIN SELECT RAISE(FAIL, 'test lyrics write failed'); END;"
        } else {
            "DROP TRIGGER reject_refresh_lyrics;"
        })?;
        Ok(())
    }
}

type RawLyricsRow = (
    MusicId,
    String,
    String,
    String,
    i64,
    String,
    String,
    String,
    String,
    i64,
    i64,
    i64,
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MusicLyricsRow {
    pub music_id: MusicId,
    pub format: LyricsFormat,
    pub source: LyricsSource,
    pub raw_text: String,
    pub raw_size: u64,
    pub content_hash: String,
    pub parse_status: LyricsParseStatus,
    pub last_error: String,
    pub sidecar_path: String,
    pub sidecar_mtime_ms: u64,
    pub sidecar_size: u64,
    pub updated_at_ms: u64,
}

impl MusicLyricsRow {
    pub(crate) fn status(&self) -> LyricsStatus {
        match self.parse_status {
            LyricsParseStatus::Ok => match self.format {
                LyricsFormat::Lrc | LyricsFormat::Vtt | LyricsFormat::Ttml | LyricsFormat::Structured => {
                    LyricsStatus::Synced
                }
                LyricsFormat::Plain | LyricsFormat::Unknown => LyricsStatus::Plain,
            },
            LyricsParseStatus::Invalid => LyricsStatus::ParseFailed,
            LyricsParseStatus::Unsupported | LyricsParseStatus::TooLarge | LyricsParseStatus::DecodeFailed => {
                LyricsStatus::Unsupported
            }
            LyricsParseStatus::Empty => LyricsStatus::Empty,
        }
    }

    #[cfg(test)]
    fn quality_rank(&self) -> u8 {
        match self.status() {
            LyricsStatus::Synced => 4,
            LyricsStatus::Plain => 3,
            LyricsStatus::ParseFailed => 2,
            LyricsStatus::Unsupported => 1,
            LyricsStatus::Empty => 0,
            LyricsStatus::PermissionDenied | LyricsStatus::Unavailable => 0,
        }
    }

    #[cfg(test)]
    fn source_rank(&self) -> u8 {
        match self.source {
            LyricsSource::SidecarLrc | LyricsSource::SidecarTtml => 3,
            LyricsSource::SidecarVtt => 2,
            LyricsSource::Embedded | LyricsSource::Navidrome => 1,
            LyricsSource::Sentinel => 0,
        }
    }

    #[cfg(test)]
    fn is_better_than(&self, other: &Self) -> bool {
        (self.quality_rank(), self.source_rank()) > (other.quality_rank(), other.source_rank())
    }

    pub(crate) fn project_music_lyrics(&self, requested_music_id: MusicId, resolved_music_id: MusicId) -> MusicLyrics {
        match self.status() {
            LyricsStatus::Synced => self.project_timed_lyrics(requested_music_id, resolved_music_id),
            LyricsStatus::Plain | LyricsStatus::ParseFailed => MusicLyrics {
                requested_music_id,
                resolved_music_id,
                source_endpoint_id: None,
                source_auth_epoch: None,
                status: self.status(),
                format: self.format,
                source: self.source,
                content_hash: self.content_hash.clone(),
                parse_status: self.parse_status,
                lines: Vec::new(),
                plain_text: self.raw_text.clone(),
                updated_at_ms: self.updated_at_ms,
            },
            LyricsStatus::Unsupported => MusicLyrics::unsupported_sentinel(
                requested_music_id.clone(),
                resolved_music_id,
                self.format,
                self.parse_status,
                self.unsupported_content_hash(&requested_music_id),
                self.updated_at_ms,
            ),
            LyricsStatus::Empty => MusicLyrics::empty(requested_music_id, resolved_music_id),
            LyricsStatus::PermissionDenied | LyricsStatus::Unavailable => {
                MusicLyrics::empty(requested_music_id, resolved_music_id)
            }
        }
    }

    fn project_timed_lyrics(&self, requested_music_id: MusicId, resolved_music_id: MusicId) -> MusicLyrics {
        let parsed = ParsedLyrics::from_text_with_hint(self.source, &self.raw_text, Some(self.format));
        let content_hash = if self.content_hash.is_empty() {
            parsed.content_hash
        } else {
            self.content_hash.clone()
        };

        match parsed.status {
            LyricsStatus::Synced => MusicLyrics {
                requested_music_id,
                resolved_music_id,
                source_endpoint_id: None,
                source_auth_epoch: None,
                status: LyricsStatus::Synced,
                format: parsed.format,
                source: parsed.source,
                content_hash,
                parse_status: parsed.parse_status,
                lines: parsed.lines,
                plain_text: String::new(),
                updated_at_ms: self.updated_at_ms,
            },
            LyricsStatus::Plain => MusicLyrics {
                requested_music_id,
                resolved_music_id,
                source_endpoint_id: None,
                source_auth_epoch: None,
                status: LyricsStatus::Plain,
                format: parsed.format,
                source: parsed.source,
                content_hash,
                parse_status: parsed.parse_status,
                lines: Vec::new(),
                plain_text: parsed.plain_text,
                updated_at_ms: self.updated_at_ms,
            },
            LyricsStatus::Empty => MusicLyrics::empty(requested_music_id, resolved_music_id),
            LyricsStatus::ParseFailed => MusicLyrics {
                requested_music_id,
                resolved_music_id,
                source_endpoint_id: None,
                source_auth_epoch: None,
                status: LyricsStatus::ParseFailed,
                format: parsed.format,
                source: parsed.source,
                content_hash,
                parse_status: parsed.parse_status,
                lines: Vec::new(),
                plain_text: self.raw_text.clone(),
                updated_at_ms: self.updated_at_ms,
            },
            LyricsStatus::Unsupported => MusicLyrics::unsupported_sentinel(
                requested_music_id,
                resolved_music_id,
                parsed.format,
                parsed.parse_status,
                self.unsupported_content_hash_from(content_hash),
                self.updated_at_ms,
            ),
            LyricsStatus::PermissionDenied | LyricsStatus::Unavailable => {
                MusicLyrics::empty(requested_music_id, resolved_music_id)
            }
        }
    }

    fn unsupported_content_hash(&self, requested_music_id: &MusicId) -> String {
        if !self.content_hash.is_empty() {
            self.content_hash.clone()
        } else {
            format!("unsupported:{}", requested_music_id)
        }
    }

    fn unsupported_content_hash_from(&self, content_hash: String) -> String {
        if !content_hash.is_empty() {
            content_hash
        } else if !self.content_hash.is_empty() {
            self.content_hash.clone()
        } else {
            format!("unsupported:{}", self.music_id)
        }
    }
}

impl SqliteStore {
    /// Keep the observed source row and its adopted projection in one commit.
    /// A merged target follows this source only while its sidecar provenance
    /// still belongs to this file; independent target lyrics remain intact.
    pub(in crate::db::sqlite_store) fn commit_observed_music_lyrics_in_tx(
        tx: &Transaction<'_>,
        music_id: &MusicId,
        local_path: &str,
        row: Option<MusicLyricsRow>,
    ) -> Result<bool> {
        let previous = Self::read_music_lyrics_row_in_conn(tx, music_id)?;
        let mut changed = Self::observed_lyrics_changed(previous.as_ref(), row.as_ref());
        let effective = Self::resolve_music_id_in_conn(tx, music_id)?;
        if let Some(effective) = effective.filter(|effective| effective != music_id) {
            let adopted = Self::read_music_lyrics_row_in_conn(tx, &effective)?;
            let follows_source = adopted.as_ref().is_none_or(|adopted| {
                !adopted.sidecar_path.is_empty()
                    && (previous
                        .as_ref()
                        .is_some_and(|previous| previous.sidecar_path == adopted.sidecar_path)
                        || lianyin_media::lyrics::SIDECAR_LYRICS.iter().any(|(extension, _)| {
                            adopted.sidecar_path
                                == lianyin_share::normalize_path(
                                    &std::path::Path::new(local_path).with_extension(extension),
                                )
                        }))
            });
            if follows_source {
                changed |= Self::observed_lyrics_changed(adopted.as_ref(), row.as_ref());
                Self::write_observed_lyrics_in_tx(tx, &effective, row.clone())?;
            }
        }
        Self::write_observed_lyrics_in_tx(tx, music_id, row)?;
        Ok(changed)
    }

    fn observed_lyrics_changed(previous: Option<&MusicLyricsRow>, next: Option<&MusicLyricsRow>) -> bool {
        match (previous, next) {
            (Some(previous), Some(next)) => {
                previous.content_hash != next.content_hash
                    || previous.format != next.format
                    || previous.source != next.source
                    || previous.parse_status != next.parse_status
                    || previous.last_error != next.last_error
            }
            (None, None) => false,
            _ => true,
        }
    }

    fn write_observed_lyrics_in_tx(
        tx: &Transaction<'_>,
        music_id: &MusicId,
        row: Option<MusicLyricsRow>,
    ) -> Result<()> {
        match row {
            Some(mut row) => {
                row.music_id = music_id.clone();
                Self::upsert_music_lyrics_in_conn(tx, &row)?;
            }
            None => {
                tx.execute("DELETE FROM music_lyrics WHERE music_id=?1", [music_id])?;
            }
        }
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn copy_missing_music_lyrics_in_tx(
        tx: &Transaction<'_>,
        from_id: &MusicId,
        to_id: &MusicId,
    ) -> Result<()> {
        if Self::read_music_lyrics_row_in_conn(tx, to_id)?.is_none()
            && let Some(mut row) = Self::read_music_lyrics_row_in_conn(tx, from_id)?
        {
            row.music_id = to_id.clone();
            Self::upsert_music_lyrics_in_conn(tx, &row)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn resolve_music_id(&self, requested_music_id: &MusicId) -> Result<Option<MusicId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::resolve_music_id_in_conn(&conn, requested_music_id)
    }

    #[cfg(test)]
    pub(crate) fn get_music_lyrics_row(&self, requested_music_id: &MusicId) -> Result<Option<MusicLyricsRow>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let Some(resolved_music_id) = Self::resolve_music_id_in_conn(&conn, requested_music_id)? else {
            return Ok(None);
        };
        Self::read_music_lyrics_row_in_conn(&conn, &resolved_music_id)
    }

    pub(crate) fn resolve_music_lyrics_row(
        &self,
        requested_music_id: &MusicId,
    ) -> Result<Option<(MusicId, Option<MusicLyricsRow>)>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let Some(resolved_music_id) = Self::resolve_music_id_in_conn(&conn, requested_music_id)? else {
            return Ok(None);
        };
        let row = Self::read_music_lyrics_row_in_conn(&conn, &resolved_music_id)?;
        Ok(Some((resolved_music_id, row)))
    }

    #[cfg(test)]
    pub(crate) fn upsert_music_lyrics(&self, row: &MusicLyricsRow) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::upsert_music_lyrics_in_conn(&conn, row)
    }

    #[cfg(test)]
    pub(crate) fn replace_resolved_music_lyrics(
        &self,
        requested_music_id: &MusicId,
        row: Option<MusicLyricsRow>,
    ) -> Result<Option<MusicId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let Some(resolved_music_id) = Self::resolve_music_id_in_conn(&conn, requested_music_id)? else {
            return Ok(None);
        };

        match row {
            Some(mut row) => {
                row.music_id = resolved_music_id.clone();
                Self::upsert_music_lyrics_in_conn(&conn, &row)?;
            }
            None => {
                conn.execute(
                    "DELETE FROM music_lyrics WHERE music_id = ?1",
                    params![&resolved_music_id],
                )?;
            }
        }

        Ok(Some(resolved_music_id))
    }

    #[cfg(test)]
    pub(crate) fn merge_or_move_music_lyrics(&self, from_id: &MusicId, to_id: &MusicId) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::merge_or_move_music_lyrics_in_tx(&tx, from_id, to_id)?;
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn merge_or_move_music_lyrics_in_tx(
        tx: &Transaction<'_>,
        from_id: &MusicId,
        to_id: &MusicId,
    ) -> Result<()> {
        if from_id == to_id {
            return Ok(());
        }

        let Some(from_row) = Self::read_music_lyrics_row_in_conn(tx, from_id)? else {
            return Ok(());
        };
        let to_row = Self::read_music_lyrics_row_in_conn(tx, to_id)?;

        match to_row {
            None => {
                tx.execute(
                    "UPDATE music_lyrics SET music_id = ?1 WHERE music_id = ?2",
                    params![to_id, from_id],
                )?;
            }
            Some(to_row) => {
                let mut winner = if from_row.is_better_than(&to_row) {
                    from_row
                } else {
                    to_row
                };
                winner.music_id = to_id.clone();
                Self::upsert_music_lyrics_in_conn(tx, &winner)?;
                tx.execute("DELETE FROM music_lyrics WHERE music_id = ?1", params![from_id])?;
            }
        }

        Ok(())
    }

    fn resolve_music_id_in_conn(conn: &Connection, requested_music_id: &MusicId) -> Result<Option<MusicId>> {
        super::super::resource::resolve_identity_in_conn(conn, requested_music_id)
    }

    pub(super) fn read_music_lyrics_row_in_conn(
        conn: &Connection,
        music_id: &MusicId,
    ) -> Result<Option<MusicLyricsRow>> {
        let raw_row: Option<RawLyricsRow> = conn
            .query_row(
                "SELECT music_id, format, source, raw_text, raw_size, content_hash, parse_status, \
                 last_error, sidecar_path, sidecar_mtime_ms, sidecar_size, updated_at_ms \
                 FROM music_lyrics WHERE music_id = ?1",
                params![music_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                    ))
                },
            )
            .optional()?;

        raw_row.map(Self::decode_music_lyrics_row).transpose()
    }

    pub(in crate::db::sqlite_store) fn upsert_music_lyrics_in_conn(
        conn: &Connection,
        row: &MusicLyricsRow,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO music_lyrics (
                music_id, format, source, raw_text, raw_size, content_hash, parse_status,
                last_error, sidecar_path, sidecar_mtime_ms, sidecar_size, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
            ON CONFLICT(music_id) DO UPDATE SET
                format = excluded.format,
                source = excluded.source,
                raw_text = excluded.raw_text,
                raw_size = excluded.raw_size,
                content_hash = excluded.content_hash,
                parse_status = excluded.parse_status,
                last_error = excluded.last_error,
                sidecar_path = excluded.sidecar_path,
                sidecar_mtime_ms = excluded.sidecar_mtime_ms,
                sidecar_size = excluded.sidecar_size,
                updated_at_ms = excluded.updated_at_ms",
            params![
                &row.music_id,
                Self::lyrics_format_to_sql(row.format),
                Self::lyrics_source_to_sql(row.source),
                &row.raw_text,
                row.raw_size as i64,
                &row.content_hash,
                Self::lyrics_parse_status_to_sql(row.parse_status),
                &row.last_error,
                &row.sidecar_path,
                row.sidecar_mtime_ms as i64,
                row.sidecar_size as i64,
                row.updated_at_ms as i64,
            ],
        )?;
        Ok(())
    }

    fn decode_music_lyrics_row(raw: RawLyricsRow) -> Result<MusicLyricsRow> {
        Ok(MusicLyricsRow {
            music_id: raw.0,
            format: Self::lyrics_format_from_sql(&raw.1)?,
            source: Self::lyrics_source_from_sql(&raw.2)?,
            raw_text: raw.3,
            raw_size: Self::non_negative_i64_to_u64(raw.4, "music_lyrics.raw_size")?,
            content_hash: raw.5,
            parse_status: Self::lyrics_parse_status_from_sql(&raw.6)?,
            last_error: raw.7,
            sidecar_path: raw.8,
            sidecar_mtime_ms: Self::non_negative_i64_to_u64(raw.9, "music_lyrics.sidecar_mtime_ms")?,
            sidecar_size: Self::non_negative_i64_to_u64(raw.10, "music_lyrics.sidecar_size")?,
            updated_at_ms: Self::non_negative_i64_to_u64(raw.11, "music_lyrics.updated_at_ms")?,
        })
    }

    fn non_negative_i64_to_u64(value: i64, field: &str) -> Result<u64> {
        u64::try_from(value).map_err(|_| anyhow!("{field} must be non-negative"))
    }

    fn lyrics_format_to_sql(value: LyricsFormat) -> &'static str {
        match value {
            LyricsFormat::Lrc => "lrc",
            LyricsFormat::Vtt => "vtt",
            LyricsFormat::Structured => "structured",
            LyricsFormat::Ttml => "ttml",
            LyricsFormat::Plain => "plain",
            LyricsFormat::Unknown => "unknown",
        }
    }

    fn lyrics_format_from_sql(value: &str) -> Result<LyricsFormat> {
        match value {
            "lrc" => Ok(LyricsFormat::Lrc),
            "vtt" => Ok(LyricsFormat::Vtt),
            "structured" => Ok(LyricsFormat::Structured),
            "ttml" => Ok(LyricsFormat::Ttml),
            "plain" => Ok(LyricsFormat::Plain),
            "unknown" => Ok(LyricsFormat::Unknown),
            _ => Err(anyhow!("unknown lyrics format: {value}")),
        }
    }

    fn lyrics_source_to_sql(value: LyricsSource) -> &'static str {
        match value {
            LyricsSource::SidecarLrc => "sidecar_lrc",
            LyricsSource::SidecarVtt => "sidecar_vtt",
            LyricsSource::Navidrome => "navidrome",
            LyricsSource::SidecarTtml => "sidecar_ttml",
            LyricsSource::Embedded => "embedded",
            LyricsSource::Sentinel => "sentinel",
        }
    }

    fn lyrics_source_from_sql(value: &str) -> Result<LyricsSource> {
        match value {
            "sidecar_lrc" => Ok(LyricsSource::SidecarLrc),
            "sidecar_vtt" => Ok(LyricsSource::SidecarVtt),
            "navidrome" => Ok(LyricsSource::Navidrome),
            "sidecar_ttml" => Ok(LyricsSource::SidecarTtml),
            "embedded" => Ok(LyricsSource::Embedded),
            "sentinel" => Ok(LyricsSource::Sentinel),
            _ => Err(anyhow!("unknown lyrics source: {value}")),
        }
    }

    fn lyrics_parse_status_to_sql(value: LyricsParseStatus) -> &'static str {
        match value {
            LyricsParseStatus::Ok => "ok",
            LyricsParseStatus::Empty => "empty",
            LyricsParseStatus::Invalid => "invalid",
            LyricsParseStatus::Unsupported => "unsupported",
            LyricsParseStatus::TooLarge => "too_large",
            LyricsParseStatus::DecodeFailed => "decode_failed",
        }
    }

    fn lyrics_parse_status_from_sql(value: &str) -> Result<LyricsParseStatus> {
        match value {
            "ok" => Ok(LyricsParseStatus::Ok),
            "empty" => Ok(LyricsParseStatus::Empty),
            "invalid" => Ok(LyricsParseStatus::Invalid),
            "unsupported" => Ok(LyricsParseStatus::Unsupported),
            "too_large" => Ok(LyricsParseStatus::TooLarge),
            "decode_failed" => Ok(LyricsParseStatus::DecodeFailed),
            _ => Err(anyhow!("unknown lyrics parse status: {value}")),
        }
    }
}

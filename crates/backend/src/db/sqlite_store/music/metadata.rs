use super::*;

impl SqliteStore {
    /// 共用 upsert 语句（写入全部结构化列 + detail JSON）
    pub(in crate::db::sqlite_store) fn upsert_music_row(conn: &Connection, music: &Music) -> Result<BTreeSet<String>> {
        let artists_json = serde_json::to_string(&music.meta.artists)?;
        let detail_json = serde_json::to_string(&music.detail)?;
        let norm = MusicNormFields::from_meta(&music.meta);
        let keys = MusicSearchKeyFields::from_meta(&music.meta);
        let normalized_local_path = lianyin_share::normalize_path_string(&music.private.local_path);
        let (origin_type, origin_endpoint_id, origin_remote_id, origin_endpoints_json) = match &music.private.origin {
            MusicOrigin::Local => ("Local", String::new(), String::new(), "[]".to_string()),
            MusicOrigin::Remote { endpoints } => {
                let first = endpoints.first();
                (
                    "Remote",
                    first.map(|s| s.endpoint_id.clone()).unwrap_or_default(),
                    first.map(|s| s.remote_id.to_string()).unwrap_or_default(),
                    serde_json::to_string(endpoints).unwrap_or_else(|_| "[]".to_string()),
                )
            }
        };

        let file_name = if origin_type == "Local" && music.meta.file_name.is_empty() {
            Path::new(&music.private.local_path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            music.meta.file_name.clone()
        };
        conn.prepare_cached(
            "INSERT INTO music \
             (id, hash, cover_hash, album_cover_hash, title, title_norm, artist, artist_norm, artists, \
              album, album_norm, album_artist, album_artist_norm, quality, size, duration_ms, source, \
              track_number, disc_number, year, genre, artist_letter, \
              detail, library_id, local_path, scrape_status, last_modified, \
              play_count, play_progress, origin_type, origin_endpoint_id, \
              origin_remote_id, origin_endpoints, random_rank, canonical_id, \
              title_exact_key, title_sort_key, title_script_bucket, title_script_local_key, \
              artist_exact_key, artist_sort_key, artist_script_bucket, artist_script_local_key, \
              album_exact_key, album_sort_key, album_script_bucket, album_script_local_key, \
              album_artist_exact_key, album_artist_sort_key, album_artist_script_bucket, album_artist_script_local_key, file_name, title_original, artist_original, album_original, album_artist_original) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, \
                     ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, \
                 ?28, ?29, ?30, ?31, ?32, ?33, ABS(RANDOM()), ?34, \
                 ?35, ?36, ?37, ?38, ?39, ?40, ?41, ?42, ?43, ?44, ?45, ?46, ?47, ?48, ?49, ?50, ?51, ?52, ?53, ?54, ?55) \
             ON CONFLICT(id) DO UPDATE SET \
              hash = excluded.hash, \
              cover_hash = excluded.cover_hash, \
              album_cover_hash = excluded.album_cover_hash, \
              title = excluded.title, \
              title_norm = excluded.title_norm, \
              artist = excluded.artist, \
              artist_norm = excluded.artist_norm, \
              artists = excluded.artists, \
              album = excluded.album, \
              album_norm = excluded.album_norm, \
              album_artist = excluded.album_artist, \
              album_artist_norm = excluded.album_artist_norm, \
              quality = excluded.quality, \
              size = excluded.size, \
              duration_ms = excluded.duration_ms, \
              source = excluded.source, \
              track_number = excluded.track_number, \
              disc_number = excluded.disc_number, \
              year = excluded.year, \
              genre = excluded.genre, \
              artist_letter = excluded.artist_letter, \
              detail = excluded.detail, \
              library_id = excluded.library_id, \
              local_path = excluded.local_path, \
              scrape_status = excluded.scrape_status, \
              last_modified = excluded.last_modified, \
              play_count = excluded.play_count, \
              play_progress = excluded.play_progress, \
              origin_type = excluded.origin_type, \
              origin_endpoint_id = excluded.origin_endpoint_id, \
                            origin_remote_id = excluded.origin_remote_id, \
                            origin_endpoints = excluded.origin_endpoints, \
                            title_exact_key = excluded.title_exact_key, \
                            title_sort_key = excluded.title_sort_key, \
                            title_script_bucket = excluded.title_script_bucket, \
                            title_script_local_key = excluded.title_script_local_key, \
                            artist_exact_key = excluded.artist_exact_key, \
                            artist_sort_key = excluded.artist_sort_key, \
                            artist_script_bucket = excluded.artist_script_bucket, \
                            artist_script_local_key = excluded.artist_script_local_key, \
                            album_exact_key = excluded.album_exact_key, \
                            album_sort_key = excluded.album_sort_key, \
                            album_script_bucket = excluded.album_script_bucket, \
                            album_script_local_key = excluded.album_script_local_key, \
                            album_artist_exact_key = excluded.album_artist_exact_key, \
                            album_artist_sort_key = excluded.album_artist_sort_key, \
                            album_artist_script_bucket = excluded.album_artist_script_bucket, \
                            album_artist_script_local_key = excluded.album_artist_script_local_key, \
                            title_original = excluded.title_original, artist_original = excluded.artist_original, \
                            album_original = excluded.album_original, album_artist_original = excluded.album_artist_original, \
                            file_name = CASE WHEN excluded.origin_type = 'Local' AND music.file_name <> '' THEN music.file_name ELSE excluded.file_name END",
        )?
        .execute(params![
                &music.meta.id,
                &music.meta.hash,
                &music.meta.cover_hash,
                &music.meta.album_cover_hash,
                &music.meta.title,
                &norm.title,
                &music.meta.artist,
                &norm.artist,
                &artists_json,
                &music.meta.album,
                &norm.album,
                &music.meta.album_artist,
                &norm.album_artist,
                &music.meta.quality,
                music.meta.size as i64,
                music.meta.duration_ms as i64,
                &music.meta.source,
                music.meta.track_number as i64,
                music.meta.disc_number as i64,
                music.meta.year as i64,
                &music.meta.genre,
                &music.meta.artist_letter,
                &detail_json,
                &music.private.library_id,
                &normalized_local_path,
                music.private.scrape_status.to_sql_str(),
                music.private.last_modified as i64,
                music.private.play_count as i64,
                music.private.play_progress as i64,
                origin_type,
                &origin_endpoint_id,
                &origin_remote_id,
                &origin_endpoints_json,
                &music.private.canonical_id,
                &keys.title_exact,
                &keys.title_sort,
                keys.title_script_bucket,
                &keys.title_script_local_key,
                &keys.artist_exact,
                &keys.artist_sort,
                keys.artist_script_bucket,
                &keys.artist_script_local_key,
                &keys.album_exact,
                &keys.album_sort,
                keys.album_script_bucket,
                &keys.album_script_local_key,
                &keys.album_artist_exact,
                &keys.album_artist_sort,
                keys.album_artist_script_bucket,
                &keys.album_artist_script_local_key,
                &file_name,
                &norm.title_original,
                &norm.artist_original,
                &norm.album_original,
                &norm.album_artist_original,
        ])?;
        let changed_libraries = super::super::resource::record_music_input(conn, music)?;
        if matches!(music.private.origin, MusicOrigin::Local) {
            super::super::catalog::initialize_local_basis(conn, music)?;
        } else {
            super::super::catalog::initialize_independent_basis(conn, &music.meta)?;
        }
        super::super::catalog::save_evidence(conn, &music.meta)?;
        Ok(changed_libraries)
    }

    pub(in crate::db::sqlite_store) fn update_music_search_keys_in_conn(
        conn: &Connection,
        music_id: &str,
        keys: &MusicSearchKeyFields,
    ) -> Result<()> {
        conn.execute(
            "UPDATE music SET \
                title_exact_key = ?1, artist_exact_key = ?2, album_exact_key = ?3, album_artist_exact_key = ?4, \
                title_sort_key = ?5, title_script_bucket = ?6, title_script_local_key = ?7, \
                artist_sort_key = ?8, artist_script_bucket = ?9, artist_script_local_key = ?10, \
                album_sort_key = ?11, album_script_bucket = ?12, album_script_local_key = ?13, \
                album_artist_sort_key = ?14, album_artist_script_bucket = ?15, album_artist_script_local_key = ?16 \
             WHERE id = ?17",
            params![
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
                music_id,
            ],
        )?;
        Ok(())
    }

    // ========== Scrape support ==========

    /// Fixture-only raw writer. Production extraction requires a resource claim
    /// and the adoption transaction; it cannot bypass maintenance policies.
    #[cfg(test)]
    pub fn update_music_metadata(&self, music: &Music) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::write_music_metadata_in_tx(&tx, music, &music.private.scrape_status)?;
        tx.commit()?;
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn write_music_metadata_in_tx(
        tx: &Connection,
        music: &Music,
        scrape_status: &ScrapeStatus,
    ) -> Result<()> {
        let artists_json = serde_json::to_string(&music.meta.artists)?;
        let detail_json = serde_json::to_string(&music.detail)?;
        let norm = MusicNormFields::from_meta(&music.meta);
        let keys = MusicSearchKeyFields::from_meta(&music.meta);
        tx.execute(
            "UPDATE music SET \
                hash = ?1, cover_hash = ?2, album_cover_hash = ?3, \
                title = ?4, artist = ?5, artists = ?6, \
                album = ?7, album_artist = ?8, quality = ?9, size = ?10, \
                duration_ms = ?11, source = ?12, track_number = ?13, \
                disc_number = ?14, year = ?15, genre = ?16, artist_letter = ?17, \
                detail = ?18, scrape_status = ?19, last_modified = ?20, \
                title_norm = ?22, artist_norm = ?23, album_norm = ?24, album_artist_norm = ?25, \
                file_name = CASE WHEN file_name <> '' THEN file_name ELSE ?26 END , title_original = ?27, artist_original = ?28, album_original = ?29, album_artist_original = ?30 \
             WHERE id = ?21",
            params![
                &music.meta.hash,
                &music.meta.cover_hash,
                &music.meta.album_cover_hash,
                &music.meta.title,
                &music.meta.artist,
                &artists_json,
                &music.meta.album,
                &music.meta.album_artist,
                &music.meta.quality,
                music.meta.size as i64,
                music.meta.duration_ms as i64,
                &music.meta.source,
                music.meta.track_number as i64,
                music.meta.disc_number as i64,
                music.meta.year as i64,
                &music.meta.genre,
                &music.meta.artist_letter,
                &detail_json,
                scrape_status.to_sql_str(),
                music.private.last_modified as i64,
                &music.meta.id,
                &norm.title,
                &norm.artist,
                &norm.album,
                &norm.album_artist,
                &music.meta.file_name,
                &norm.title_original,
                &norm.artist_original,
                &norm.album_original,
                &norm.album_artist_original,
            ],
        )?;
        super::super::catalog::save_evidence(tx, &music.meta)?;
        Self::update_music_search_keys_in_conn(tx, music.meta.id.as_str(), &keys)?;
        Ok(())
    }
}

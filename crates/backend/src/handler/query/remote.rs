//! Apply the receiving catalog's positions before taking a visible window.
//! Only additional raw pages needed to fill that window are requested.
use super::Handler;
use anyhow::{Result, ensure};
use lianyin_share::structs::{emit::MusicMetadataUpdatedMsg, music::MusicMeta, query::RemoteTrackCursor};

pub(super) struct TrackWindow {
    pub items: Vec<MusicMeta>,
    pub cursor: RemoteTrackCursor,
    pub more: bool,
    start: u64,
    limit: u32,
    raw_total: Option<u64>,
    revision: Option<String>,
}

impl TrackWindow {
    pub fn new(offset: u32, limit: u32, continuation: Option<RemoteTrackCursor>) -> Self {
        Self {
            start: offset.into(),
            limit,
            cursor: continuation.unwrap_or_default(),
            more: true,
            items: Vec::new(),
            raw_total: None,
            revision: None,
        }
    }

    pub fn detail(offset: u32, limit: u32, continuation: Option<RemoteTrackCursor>) -> Self {
        let limit = if limit == 0 { 200 } else { limit.min(500) };
        Self::new(offset, limit, continuation)
    }

    pub fn remaining(&self) -> u32 {
        self.limit - self.items.len() as u32
    }

    /// Return true when the visible window is ready. A detail revision
    /// identifies a local catalog view. Search retains the peer's locators.
    pub async fn accept(
        &mut self,
        handler: &Handler,
        endpoint: &str,
        items: Vec<MusicMeta>,
        total: u64,
        more: bool,
        detail_revision: Option<&str>,
    ) -> Result<bool> {
        if let Some(revision) = detail_revision {
            ensure!(
                self.revision.get_or_insert_with(|| revision.to_owned()).as_str() == revision,
                "remote catalog changed; refresh required"
            );
        }
        // Different files can all project to an already visible position.
        // Bound this fetch by the publisher's raw count, not the visible count.
        let end = u64::from(self.cursor.raw_offset) + items.len() as u64;
        let raw_total = *self.raw_total.get_or_insert(total);
        ensure!(
            !more || (!items.is_empty() && end < raw_total),
            "remote catalog window did not advance; refresh required"
        );
        let localized = super::super::remote_music::localize_page(&handler.db, endpoint, &items)?;
        if !localized.updated_metas.is_empty() || !localized.identity_redirects.is_empty() {
            handler
                .scrape_scheduler
                .publish_metadata_updated(MusicMetadataUpdatedMsg {
                    metas: localized.updated_metas,
                    redirects: localized.identity_redirects,
                    ..Default::default()
                })
                .await;
        }
        let metas = if detail_revision.is_some() {
            let tracks = handler.db.get_list_music(localized.local_music_ids)?;
            ensure!(tracks.len() == items.len(), "catalog_selection_changed");
            tracks.into_iter().map(|m| m.meta).collect()
        } else {
            items
        };
        let tracks = handler.db.project_catalog_response(metas, &localized.admitted)?;
        for row in tracks {
            if row.position.is_some_and(|p| self.cursor.positions.contains(&p)) {
                continue;
            }
            if self.remaining() == 0 {
                // One file can supply the last position of this window AND the
                // first of the next. Reopen that file and skip emitted rows.
                self.cursor.raw_offset += u32::try_from(row.slot)?;
                return Ok(true);
            }
            if let Some(p) = row.position {
                self.cursor.positions.insert(p);
            }
            self.cursor.displayed += 1;
            self.cursor.duration_ms += u64::from(row.meta.duration_ms);
            if self.cursor.displayed > self.start {
                self.items.push(row.meta);
            }
        }
        self.cursor.raw_offset = u32::try_from(end)?;
        self.more = more;
        Ok(!more || self.remaining() == 0)
    }
}

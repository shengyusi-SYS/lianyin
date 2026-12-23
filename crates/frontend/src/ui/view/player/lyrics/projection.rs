use std::collections::BTreeSet;

use lianyin_share::structs::{lyrics::MusicLyrics, music::MusicId};

use super::{
    ActiveLyricsBlock, FOLLOW_PAUSE_SECONDS, LyricsBlock, LyricsLayoutMetrics, LyricsRequestSignature, active_block_at,
    lyric_blocks,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct LyricsDocumentRevision(pub(super) u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LyricsDocumentBody {
    Synced(Vec<LyricsBlock>),
    Plain(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LyricsDocumentProjection {
    pub(super) revision: LyricsDocumentRevision,
    pub(super) request_signature: LyricsRequestSignature,
    pub(super) requested_music_id: MusicId,
    pub(super) resolved_music_id: MusicId,
    pub(super) content_hash: String,
    pub(super) total_ms: u64,
    pub(super) body: LyricsDocumentBody,
    pub(super) languages: Vec<String>,
    pub(super) timing: super::highlight::TimedLines,
}

impl LyricsDocumentProjection {
    pub(super) fn matches_response(&self, request_signature: &LyricsRequestSignature, lyrics: &MusicLyrics) -> bool {
        self.request_signature.source_scope == request_signature.source_scope
            && self.request_signature.music_id == request_signature.music_id
            && self.requested_music_id == lyrics.requested_music_id
            && self.resolved_music_id == lyrics.resolved_music_id
            && self.content_hash == lyrics.content_hash
            && matches!(
                (&self.body, lyrics.status),
                (
                    LyricsDocumentBody::Synced(_),
                    lianyin_share::structs::lyrics::LyricsStatus::Synced
                ) | (
                    LyricsDocumentBody::Plain(_),
                    lianyin_share::structs::lyrics::LyricsStatus::Plain
                )
            )
    }

    pub(super) fn matches_input(
        &self,
        request_signature: &LyricsRequestSignature,
        lyrics: &MusicLyrics,
        total_ms: u64,
    ) -> bool {
        self.matches_response(request_signature, lyrics)
            && match (&self.body, lyrics.status) {
                (LyricsDocumentBody::Synced(_), lianyin_share::structs::lyrics::LyricsStatus::Synced) => {
                    self.total_ms == total_ms
                }
                (LyricsDocumentBody::Plain(_), lianyin_share::structs::lyrics::LyricsStatus::Plain) => true,
                _ => false,
            }
    }

    pub(super) fn update(
        current: &mut Option<Self>,
        next_revision: &mut u64,
        request_signature: &LyricsRequestSignature,
        lyrics: &MusicLyrics,
        total_ms: u64,
    ) -> Result<bool, &'static str> {
        if let Some(document) = current.as_mut()
            && document.matches_input(request_signature, lyrics, total_ms)
        {
            // Freshness/permission request guards may change while the accepted
            // content stays identical. Rebind those guards without replacing rows.
            if document.request_signature != *request_signature {
                document.request_signature.clone_from(request_signature);
            }
            return Ok(false);
        }

        let revision = next_revision
            .checked_add(1)
            .ok_or("lyrics document revision exhausted")?;
        let (body, total_ms) = match lyrics.status {
            lianyin_share::structs::lyrics::LyricsStatus::Synced => (
                LyricsDocumentBody::Synced(lyric_blocks(&lyrics.lines, total_ms)),
                total_ms,
            ),
            lianyin_share::structs::lyrics::LyricsStatus::Plain => {
                (LyricsDocumentBody::Plain(lyrics.plain_text.clone()), 0)
            }
            _ => return Err("lyrics document requires a ready response"),
        };
        *next_revision = revision;
        *current = Some(Self {
            revision: LyricsDocumentRevision(revision),
            request_signature: request_signature.clone(),
            requested_music_id: lyrics.requested_music_id.clone(),
            resolved_music_id: lyrics.resolved_music_id.clone(),
            content_hash: lyrics.content_hash.clone(),
            total_ms,
            languages: lyrics.translation_languages().into_iter().map(str::to_owned).collect(),
            timing: super::highlight::TimedLines::from_body(&body),
            body,
        });
        Ok(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LyricsCursorProjection {
    pub(super) document_revision: LyricsDocumentRevision,
    pub(super) active_block: Option<ActiveLyricsBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LyricsCursorDelta {
    pub(super) affected_blocks: Vec<usize>,
}

impl LyricsCursorProjection {
    pub(super) fn update(
        current: &mut Option<Self>,
        document: &LyricsDocumentProjection,
        position_ms: Option<u64>,
    ) -> Option<LyricsCursorDelta> {
        let active_block = match (&document.body, position_ms) {
            (LyricsDocumentBody::Synced(blocks), Some(position_ms)) => active_block_at(blocks, position_ms),
            _ => None,
        };
        let next = Self {
            document_revision: document.revision,
            active_block,
        };
        if current.as_ref() == Some(&next) {
            return None;
        }

        let affected_blocks = affected_blocks(
            current.as_ref().and_then(|cursor| cursor.active_block),
            next.active_block,
            document.body.block_count(),
        );
        *current = Some(next);
        Some(LyricsCursorDelta { affected_blocks })
    }
}

impl LyricsDocumentBody {
    pub(super) fn block_count(&self) -> usize {
        match self {
            Self::Synced(blocks) => blocks.len(),
            Self::Plain(_) => 0,
        }
    }
}

fn affected_blocks(old: Option<ActiveLyricsBlock>, new: Option<ActiveLyricsBlock>, block_count: usize) -> Vec<usize> {
    if block_count == 0 {
        return Vec::new();
    }
    let mut affected = BTreeSet::new();
    for active in [old, new] {
        let Some(ActiveLyricsBlock::Active(index)) = active else {
            continue;
        };
        let start = index.saturating_sub(2);
        let end = index.saturating_add(2).min(block_count.saturating_sub(1));
        affected.extend(start..=end);
    }
    affected.into_iter().collect()
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct LyricsInteractionProjection {
    pub(super) follow_enabled: bool,
    pub(super) follow_paused_until_seconds: Option<f32>,
    pub(super) programmatic_scroll_y: Option<f32>,
}

impl Default for LyricsInteractionProjection {
    fn default() -> Self {
        Self {
            follow_enabled: true,
            follow_paused_until_seconds: None,
            programmatic_scroll_y: None,
        }
    }
}

impl LyricsInteractionProjection {
    pub(super) fn pause_follow(&mut self, now_seconds: f32) -> bool {
        let until = now_seconds + FOLLOW_PAUSE_SECONDS;
        let changed = self.follow_enabled || self.follow_paused_until_seconds != Some(until);
        self.follow_enabled = false;
        self.follow_paused_until_seconds = Some(until);
        changed
    }

    pub(super) fn resume_follow(&mut self) -> bool {
        let changed = !self.follow_enabled || self.follow_paused_until_seconds.is_some();
        self.follow_enabled = true;
        self.follow_paused_until_seconds = None;
        changed
    }

    pub(super) fn advance_deadline(&mut self, now_seconds: f32) -> bool {
        if self
            .follow_paused_until_seconds
            .is_some_and(|until| now_seconds >= until)
        {
            return self.resume_follow();
        }
        false
    }

    pub(super) fn reset_for_response_change(&mut self) -> bool {
        let changed =
            !self.follow_enabled || self.follow_paused_until_seconds.is_some() || self.programmatic_scroll_y.is_some();
        *self = Self::default();
        changed
    }

    pub(super) fn clear_programmatic_scroll(&mut self) -> bool {
        self.programmatic_scroll_y.take().is_some()
    }

    pub(super) fn mark_programmatic_scroll(&mut self, target_y: f32) -> bool {
        if self.programmatic_scroll_y == Some(target_y) {
            return false;
        }
        self.programmatic_scroll_y = Some(target_y);
        true
    }

    pub(super) fn consume_programmatic_scroll_change(&mut self) -> bool {
        self.programmatic_scroll_y.take().is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LyricsLayoutProjection {
    pub(super) metrics: LyricsLayoutMetrics,
}

impl LyricsLayoutProjection {
    pub(super) fn update(current: &mut Option<Self>, metrics: LyricsLayoutMetrics, remounted: bool) -> bool {
        let next = Self { metrics };
        if !remounted && current.as_ref() == Some(&next) {
            return false;
        }
        *current = Some(next);
        true
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::lyrics::{LyricLine, LyricsFormat, LyricsParseStatus, LyricsSource, LyricsStatus};
    use uuid::Uuid;

    use super::*;
    use crate::ui::view::player::lyrics::{LyricsEpochSnapshot, LyricsRequestSignature};

    fn music_id(value: u128) -> MusicId {
        Uuid::from_u128(value).into()
    }

    fn signature(value: u128) -> LyricsRequestSignature {
        LyricsRequestSignature {
            content_revision: Default::default(),
            source_scope: super::super::LyricsSourceScope::Local,
            music_id: music_id(value),
            control_authority_revision: Some(value as u64),
            epoch_snapshot: LyricsEpochSnapshot { values: Vec::new() },
        }
    }

    fn lyrics(value: u128, status: LyricsStatus, content: &str) -> MusicLyrics {
        MusicLyrics {
            requested_music_id: music_id(value),
            resolved_music_id: music_id(value),
            source_endpoint_id: None,
            source_auth_epoch: None,
            status,
            format: LyricsFormat::Lrc,
            source: LyricsSource::Embedded,
            content_hash: format!("hash-{content}"),
            parse_status: LyricsParseStatus::Ok,
            lines: vec![
                LyricLine {
                    start_ms: 1_000,
                    end_ms: Some(2_000),
                    text: content.to_string(),
                    translation: None,
                    ..Default::default()
                },
                LyricLine {
                    start_ms: 5_000,
                    end_ms: None,
                    text: "second".to_string(),
                    translation: None,
                    ..Default::default()
                },
            ],
            plain_text: content.to_string(),
            updated_at_ms: 1,
        }
    }

    fn update_document(
        current: &mut Option<LyricsDocumentProjection>,
        next_revision: &mut u64,
        request_signature: &LyricsRequestSignature,
        lyrics: &MusicLyrics,
        total_ms: u64,
    ) -> bool {
        LyricsDocumentProjection::update(current, next_revision, request_signature, lyrics, total_ms)
            .expect("projection input should be ready")
    }

    #[test]
    fn lyrics_document_projection_reuses_blocks_for_equivalent_input() {
        let signature = signature(1);
        let lyrics = lyrics(1, LyricsStatus::Synced, "first");
        let mut document = None;
        let mut next_revision = 0;
        assert!(update_document(
            &mut document,
            &mut next_revision,
            &signature,
            &lyrics,
            10_000
        ));
        let revision = document.as_ref().unwrap().revision;
        let LyricsDocumentBody::Synced(blocks) = &document.as_ref().unwrap().body else {
            panic!("expected synced document");
        };
        let blocks_ptr = blocks.as_ptr();
        let blocks_snapshot = blocks.clone();

        assert!(!update_document(
            &mut document,
            &mut next_revision,
            &signature,
            &lyrics,
            10_000
        ));
        let projected = document.as_ref().unwrap();
        let LyricsDocumentBody::Synced(blocks) = &projected.body else {
            panic!("expected synced document");
        };
        assert_eq!(projected.revision, revision);
        assert_eq!(blocks.as_ptr(), blocks_ptr);
        assert_eq!(blocks, &blocks_snapshot);
    }

    #[test]
    fn lyrics_document_projection_retains_rows_across_freshness_changes() {
        let mut document = None;
        let mut revision = 0;
        let mut request = signature(1);
        let response = lyrics(1, LyricsStatus::Synced, "same document");
        assert!(update_document(
            &mut document,
            &mut revision,
            &request,
            &response,
            10_000
        ));
        let original = document.as_ref().unwrap().revision;
        request.content_revision.lyrics += 1;
        assert!(!update_document(
            &mut document,
            &mut revision,
            &request,
            &response,
            10_000
        ));
        assert_eq!(document.as_ref().unwrap().revision, original);
        assert_eq!(document.as_ref().unwrap().request_signature, request);
    }

    #[test]
    fn lyrics_document_projection_rebuilds_for_response_or_duration_change() {
        let mut document = None;
        let mut next_revision = 0;
        let first_signature = signature(1);
        let mut synced = lyrics(1, LyricsStatus::Synced, "first");
        assert!(update_document(
            &mut document,
            &mut next_revision,
            &first_signature,
            &synced,
            10_000
        ));
        let first_revision = document.as_ref().unwrap().revision;

        synced.content_hash = "changed".to_string();
        assert!(update_document(
            &mut document,
            &mut next_revision,
            &first_signature,
            &synced,
            10_000
        ));
        assert_ne!(document.as_ref().unwrap().revision, first_revision);
        assert!(update_document(
            &mut document,
            &mut next_revision,
            &signature(2),
            &synced,
            10_000
        ));
        assert!(update_document(
            &mut document,
            &mut next_revision,
            &signature(2),
            &synced,
            20_000
        ));

        let plain = lyrics(2, LyricsStatus::Plain, "plain");
        assert!(update_document(
            &mut document,
            &mut next_revision,
            &signature(2),
            &plain,
            10_000
        ));
        let plain_revision = document.as_ref().unwrap().revision;
        assert!(!update_document(
            &mut document,
            &mut next_revision,
            &signature(2),
            &plain,
            20_000
        ));
        assert_eq!(document.as_ref().unwrap().revision, plain_revision);
    }

    #[test]
    fn lyrics_document_projection_rebuilds_for_requested_or_resolved_music_id_change() {
        for (case, requested_music_id, resolved_music_id) in [
            ("requested music id", music_id(2), music_id(1)),
            ("resolved music id", music_id(1), music_id(2)),
        ] {
            let signature = signature(1);
            let mut lyrics = lyrics(1, LyricsStatus::Synced, "first");
            let mut document = None;
            let mut next_revision = 0;
            assert!(update_document(
                &mut document,
                &mut next_revision,
                &signature,
                &lyrics,
                10_000
            ));
            let first_revision = document.as_ref().unwrap().revision;

            lyrics.requested_music_id = requested_music_id;
            lyrics.resolved_music_id = resolved_music_id;
            assert!(
                update_document(&mut document, &mut next_revision, &signature, &lyrics, 10_000),
                "{case} must participate in document identity"
            );
            assert_ne!(document.as_ref().unwrap().revision, first_revision, "{case}");
        }
    }

    #[test]
    fn lyrics_document_projection_revision_exhaustion_preserves_state() {
        let signature = signature(1);
        let mut lyrics = lyrics(1, LyricsStatus::Synced, "first");
        let mut document = None;
        let mut next_revision = 0;
        assert!(update_document(
            &mut document,
            &mut next_revision,
            &signature,
            &lyrics,
            10_000
        ));
        let document_before = document.clone();
        lyrics.content_hash = "changed".to_string();
        next_revision = u64::MAX;

        assert_eq!(
            LyricsDocumentProjection::update(&mut document, &mut next_revision, &signature, &lyrics, 10_000,),
            Err("lyrics document revision exhausted")
        );
        assert_eq!(document, document_before);
        assert_eq!(next_revision, u64::MAX);
    }

    #[test]
    fn lyrics_document_projection_builds_without_playback_position() {
        let signature = signature(1);
        let lyrics = lyrics(1, LyricsStatus::Synced, "first");
        let mut document = None;
        let mut next_revision = 0;

        assert!(update_document(
            &mut document,
            &mut next_revision,
            &signature,
            &lyrics,
            0
        ));
        let first_revision = document.as_ref().unwrap().revision;
        assert_eq!(document.as_ref().unwrap().total_ms, 0);
        assert!(update_document(
            &mut document,
            &mut next_revision,
            &signature,
            &lyrics,
            10_000
        ));
        assert_ne!(document.as_ref().unwrap().revision, first_revision);
    }

    #[test]
    fn lyrics_cursor_projection_changes_only_at_block_boundaries() {
        let signature = signature(1);
        let lyrics = lyrics(1, LyricsStatus::Synced, "first");
        let mut document = None;
        let mut next_revision = 0;
        update_document(&mut document, &mut next_revision, &signature, &lyrics, 10_000);
        let document = document.as_ref().unwrap();
        let mut cursor = None;

        assert!(LyricsCursorProjection::update(&mut cursor, document, Some(500)).is_some());
        assert_eq!(cursor.unwrap().active_block, Some(ActiveLyricsBlock::BeforeFirst));
        assert!(LyricsCursorProjection::update(&mut cursor, document, Some(1_500)).is_some());
        assert!(LyricsCursorProjection::update(&mut cursor, document, Some(1_900)).is_none());
        assert!(LyricsCursorProjection::update(&mut cursor, document, Some(2_500)).is_some());
        assert_eq!(cursor.unwrap().active_block, Some(ActiveLyricsBlock::Interlude));
        assert!(LyricsCursorProjection::update(&mut cursor, document, Some(5_500)).is_some());
        assert!(LyricsCursorProjection::update(&mut cursor, document, Some(1_500)).is_some());
        assert!(LyricsCursorProjection::update(&mut cursor, document, None).is_some());

        assert!(LyricsCursorProjection::update(&mut cursor, document, Some(1_500)).is_some());
        let active_before_replacement = cursor.unwrap().active_block;
        let mut replacement_lyrics = lyrics.clone();
        replacement_lyrics.content_hash = "replacement".to_string();
        let mut replacement_document = None;
        update_document(
            &mut replacement_document,
            &mut next_revision,
            &signature,
            &replacement_lyrics,
            10_000,
        );
        let replacement_delta =
            LyricsCursorProjection::update(&mut cursor, replacement_document.as_ref().unwrap(), Some(1_500))
                .expect("document replacement changes the cursor binding");
        assert_eq!(cursor.unwrap().active_block, active_before_replacement);
        assert_eq!(replacement_delta.affected_blocks, vec![0, 1]);

        let mut empty_lyrics = lyrics.clone();
        empty_lyrics.lines.clear();
        let mut empty_document = None;
        update_document(
            &mut empty_document,
            &mut next_revision,
            &signature,
            &empty_lyrics,
            10_000,
        );
        assert!(LyricsCursorProjection::update(&mut cursor, empty_document.as_ref().unwrap(), Some(1_500)).is_some());
        assert_eq!(cursor.unwrap().active_block, None);
    }

    #[test]
    fn lyrics_cursor_delta_limits_affected_blocks_to_old_and_new_windows() {
        let old = Some(ActiveLyricsBlock::Active(1));
        let new = Some(ActiveLyricsBlock::Active(5));
        assert_eq!(affected_blocks(old, new, 8), vec![0, 1, 2, 3, 4, 5, 6, 7]);
        assert!(
            affected_blocks(
                Some(ActiveLyricsBlock::BeforeFirst),
                Some(ActiveLyricsBlock::Interlude),
                8,
            )
            .is_empty()
        );
    }
}

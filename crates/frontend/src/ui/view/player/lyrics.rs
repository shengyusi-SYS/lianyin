#[cfg(test)]
use bevy::window::PrimaryWindow;
use std::collections::{HashMap, VecDeque};

use bevy::{
    ecs::{query::QueryState, world::CommandQueue},
    prelude::*,
    text::{FontWeight, LineHeight},
    ui_widgets::{Button, observe},
};
use bevy_flair::prelude::{ClassList, InlineStyle};
use lianyin_share::structs::{
    lyrics::{LyricLine, LyricsStatus, MusicLyrics},
    music::MusicId,
    player_state::{PlaybackPosition, PlaybackState},
};
use ui_widget::TapActivate;

use crate::{
    i18n::I18n,
    playback_media::PlaybackMediaSource as LyricsSourceScope,
    plugin::AsyncTask,
    ui::{
        playback_display_clock::{PlaybackDisplayAnchorReason, PlaybackDisplayClock},
        playback_projection::{context_reader::PlaybackSeekGesture, current_zone::CurrentZonePlaybackProjection},
        player_state_cache::PlayerStateCache,
        ui_event::{LyricsAuthEpochChanged, MusicMetadataUpdated},
    },
};

mod highlight;
mod typography;
pub(super) use highlight::install as install_highlight;
pub(super) use typography::Typeface;
pub(crate) use typography::{effective_font, font_source, install as install_typography};
mod projection;
mod translation;
pub(super) use translation::TranslationControl;

use projection::{
    LyricsCursorDelta, LyricsCursorProjection, LyricsDocumentBody, LyricsDocumentProjection, LyricsDocumentRevision,
    LyricsInteractionProjection, LyricsLayoutProjection,
};

const CACHE_CAPACITY: usize = 16;
const MODEL_VERSION: u16 = 1;
const PARSER_VERSION: u16 = 1;
#[cfg(test)]
const LINE_HEIGHT_PX: f32 = 76.0;
const FOLLOW_PAUSE_SECONDS: f32 = 6.0;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerLyricsSection;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerLyricsViewport;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerLyricsContent;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerLyricsLine;

#[derive(Component)]
struct PlayerLyricsRowSeek {
    content: Entity,
    document_revision: LyricsDocumentRevision,
    start_ms: u64,
}

#[derive(Component)]
struct PlayerLyricsSeekContext {
    document_revision: LyricsDocumentRevision,
    gesture: PlaybackSeekGesture,
}

#[derive(Component, Default, Clone)]
struct PlayerLyricsPrimaryText;

#[derive(Component, Default, Clone)]
struct PlayerLyricsTranslationText;

#[derive(Component, Default, Clone)]
struct PlayerLyricsPlainText;

#[derive(Component, Default, Clone)]
pub(crate) struct PlayerLyricsFollowButton;

#[derive(Event)]
pub(crate) struct PlayerLyricsRetryRequested;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveLyricsBlock {
    BeforeFirst,
    Interlude,
    Active(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LyricsLineTone {
    Active,
    Near,
    Soft,
    Muted,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct LyricsLayoutMetrics {
    line_min_height: f32,
    line_gap: f32,
    primary_font_size: f32,
    translation_font_size: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LyricsAppliedDisplay {
    Idle,
    Loading { music_id: MusicId },
    Status { music_id: MusicId, status: LyricsStatus },
    Document(LyricsDocumentRevision),
}

#[derive(Debug, Clone)]
struct LyricsLineEntities {
    block_index: usize,
    line: Entity,
    primary: Vec<Entity>,
    translations: Vec<Entity>,
}

#[derive(Debug, Clone, Default)]
struct LyricsUiMount {
    content_entity: Option<Entity>,
    applied_display: Option<LyricsAppliedDisplay>,
    lines: Vec<LyricsLineEntities>,
    pending_scroll: bool,
    reset_scroll: bool,
    translation: translation::Selection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LyricsBlock {
    pub(crate) start_ms: u64,
    pub(crate) effective_end_ms: Option<u64>,
    pub(crate) lines: Vec<LyricLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LyricsCacheKey {
    pub(crate) source_scope: LyricsSourceScope,
    pub(crate) requested_music_id: MusicId,
    pub(crate) resolved_music_id: MusicId,
    pub(crate) content_hash: String,
    pub(crate) auth_epoch: Option<u64>,
    pub(crate) parser_version: u16,
    pub(crate) model_version: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LyricsEpochSnapshot {
    values: Vec<(String, u64)>,
}

impl LyricsEpochSnapshot {
    pub(crate) fn from_map(values: &HashMap<String, u64>) -> Self {
        let mut values = values
            .iter()
            .map(|(key, value)| (key.clone(), *value))
            .collect::<Vec<_>>();
        values.sort_by(|left, right| left.0.cmp(&right.0));
        Self { values }
    }

    fn max_epoch(&self) -> Option<u64> {
        self.values.iter().map(|(_, epoch)| *epoch).max()
    }

    fn epoch_for(&self, endpoint_id: &str) -> Option<u64> {
        self.values
            .iter()
            .find_map(|(candidate, epoch)| (candidate == endpoint_id).then_some(*epoch))
    }

    fn without_endpoint(&self, endpoint_id: &str) -> Self {
        let values = self
            .values
            .iter()
            .filter(|(candidate, _)| candidate != endpoint_id)
            .cloned()
            .collect();
        Self { values }
    }

    fn compatible_for_landing(
        &self,
        current: &Self,
        source_endpoint_id: Option<&str>,
        source_auth_epoch: Option<u64>,
    ) -> bool {
        if self == current {
            return true;
        }

        let (Some(endpoint_id), Some(auth_epoch)) = (source_endpoint_id, source_auth_epoch) else {
            return false;
        };
        if self.epoch_for(endpoint_id).is_some() {
            return false;
        }
        if current.epoch_for(endpoint_id) == Some(auth_epoch) {
            return current.without_endpoint(endpoint_id) == *self;
        }

        false
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
struct LyricsContentRevision {
    lyrics: u64,
    observation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LyricsRequestGuard {
    content_revision: LyricsContentRevision,
    pub(crate) generation: u64,
    pub(crate) music_id: MusicId,
    pub(crate) control_authority_revision: Option<u64>,
    pub(crate) epoch_snapshot: LyricsEpochSnapshot,
    pub(crate) source_scope: LyricsSourceScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedLyricsEntry {
    signature: LyricsRequestSignature,
    key: LyricsCacheKey,
    lyrics: MusicLyrics,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PlayerLyricsDisplayState {
    Idle,
    Loading { music_id: MusicId },
    Ready { lyrics: MusicLyrics },
    Status { music_id: MusicId, status: LyricsStatus },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LyricsRequestSignature {
    content_revision: LyricsContentRevision,
    source_scope: LyricsSourceScope,
    music_id: MusicId,
    control_authority_revision: Option<u64>,
    epoch_snapshot: LyricsEpochSnapshot,
}

#[derive(Resource, Debug, Clone)]
pub(crate) struct PlayerLyricsState {
    content_revision: LyricsContentRevision,
    source_scope: LyricsSourceScope,
    pub(crate) lyrics_request_generation: u64,
    in_flight: Option<LyricsRequestGuard>,
    current_signature: Option<LyricsRequestSignature>,
    display_state: PlayerLyricsDisplayState,
    cache: VecDeque<CachedLyricsEntry>,
    document: Option<LyricsDocumentProjection>,
    cursor: Option<LyricsCursorProjection>,
    next_document_revision: u64,
    word_position: Option<(u64, bool)>,
    interaction: LyricsInteractionProjection,
    layout: Option<LyricsLayoutProjection>,
    ui_mount: LyricsUiMount,
}

impl Default for PlayerLyricsState {
    fn default() -> Self {
        Self {
            content_revision: LyricsContentRevision::default(),
            source_scope: LyricsSourceScope::Local,
            lyrics_request_generation: 0,
            in_flight: None,
            current_signature: None,
            display_state: PlayerLyricsDisplayState::Idle,
            cache: VecDeque::new(),
            document: None,
            cursor: None,
            next_document_revision: 0,
            word_position: None,
            interaction: LyricsInteractionProjection::default(),
            layout: None,
            ui_mount: LyricsUiMount::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LyricsLanding {
    Applied,
    Discarded,
    ClearedRemote,
}

pub(super) enum CoverLyricsPreview<'a> {
    Lines([&'a str; 2]),
    Status(&'static str),
}

impl PlayerLyricsState {
    /// The cover can preview the opening lines before the first line becomes active.
    pub(super) fn cover_preview(&self) -> CoverLyricsPreview<'_> {
        let Some(document) = self.document.as_ref() else {
            return match &self.display_state {
                PlayerLyricsDisplayState::Idle => CoverLyricsPreview::Status("player-lyrics-empty"),
                PlayerLyricsDisplayState::Status { status, .. } => {
                    CoverLyricsPreview::Status(lyrics_status_i18n_key(*status))
                }
                PlayerLyricsDisplayState::Loading { .. } | PlayerLyricsDisplayState::Ready { .. } => {
                    CoverLyricsPreview::Lines([""; 2])
                }
            };
        };
        let lines = match &document.body {
            LyricsDocumentBody::Synced(blocks) => {
                let index = match self.cursor.as_ref().and_then(|cursor| cursor.active_block) {
                    Some(ActiveLyricsBlock::BeforeFirst) => 0,
                    Some(ActiveLyricsBlock::Active(index)) => index,
                    Some(ActiveLyricsBlock::Interlude) | None => return CoverLyricsPreview::Lines([""; 2]),
                };
                [index, index + 1].map(|index| {
                    blocks
                        .get(index)
                        .and_then(|block| block.lines.first())
                        .map(|line| line.text.as_str())
                        .unwrap_or_default()
                })
            }
            LyricsDocumentBody::Plain(text) => {
                let mut lines = text.lines();
                [lines.next().unwrap_or_default(), lines.next().unwrap_or_default()]
            }
        };
        CoverLyricsPreview::Lines(lines)
    }

    fn bind_source(&mut self, source: LyricsSourceScope) {
        if self.source_scope == source {
            return;
        }
        self.source_scope = source;
        self.current_signature = None;
        self.in_flight = None;
        self.display_state = PlayerLyricsDisplayState::Idle;
        self.clear_document_and_cursor();
        self.reset_interaction_for_response_change();
    }

    pub(crate) fn begin_request(
        &mut self,
        music_id: MusicId,
        control_authority_revision: Option<u64>,
        epoch_snapshot: LyricsEpochSnapshot,
    ) -> LyricsRequestGuard {
        self.lyrics_request_generation = self.lyrics_request_generation.saturating_add(1);
        let guard = LyricsRequestGuard {
            content_revision: self.content_revision,
            generation: self.lyrics_request_generation,
            music_id: music_id.clone(),
            control_authority_revision,
            source_scope: self.source_scope.clone(),
            epoch_snapshot,
        };
        self.current_signature = Some(LyricsRequestSignature {
            content_revision: self.content_revision,
            source_scope: self.source_scope.clone(),
            music_id: music_id.clone(),
            control_authority_revision,
            epoch_snapshot: guard.epoch_snapshot.clone(),
        });
        self.in_flight = Some(guard.clone());
        if !matches!(&self.display_state, PlayerLyricsDisplayState::Ready { lyrics } if lyrics.requested_music_id == music_id)
        {
            self.display_state = PlayerLyricsDisplayState::Loading { music_id };
            self.clear_document_and_cursor();
            self.reset_interaction_for_response_change();
        }
        guard
    }

    /// Compare the live state by reference. Only a miss needs a sorted epoch
    /// snapshot for a cache lookup or a new request.
    fn request_is_current(&self, music_id: &MusicId, authority: Option<u64>, epochs: &HashMap<String, u64>) -> bool {
        let Some(signature) = &self.current_signature else {
            return false;
        };
        if &signature.music_id != music_id
            || signature.source_scope != self.source_scope
            || signature.content_revision != self.content_revision
            || signature.control_authority_revision != authority
        {
            return false;
        }
        if self.source_scope == LyricsSourceScope::Local {
            let observed = &signature.epoch_snapshot.values;
            if epochs.len() != observed.len()
                || observed
                    .iter()
                    .any(|(endpoint, epoch)| epochs.get(endpoint) != Some(epoch))
            {
                return false;
            }
        }
        match &self.display_state {
            PlayerLyricsDisplayState::Loading { music_id: loading } => loading == music_id && self.in_flight.is_some(),
            PlayerLyricsDisplayState::Ready { lyrics } => &lyrics.requested_music_id == music_id,
            PlayerLyricsDisplayState::Status { music_id: shown, .. } => shown == music_id,
            PlayerLyricsDisplayState::Idle => false,
        }
    }

    fn cached_for_request(&self, signature: &LyricsRequestSignature) -> Option<MusicLyrics> {
        self.cache
            .iter()
            .rev()
            .find(|entry| entry.signature == *signature)
            .map(|entry| entry.lyrics.clone())
    }

    pub(crate) fn apply_cached_if_available(
        &mut self,
        music_id: &MusicId,
        control_authority_revision: Option<u64>,
        epoch_snapshot: &LyricsEpochSnapshot,
    ) -> bool {
        let signature = LyricsRequestSignature {
            content_revision: self.content_revision,
            source_scope: self.source_scope.clone(),
            music_id: music_id.clone(),
            control_authority_revision,
            epoch_snapshot: epoch_snapshot.clone(),
        };
        let Some(lyrics) = self.cached_for_request(&signature) else {
            return false;
        };
        self.current_signature = Some(signature);
        self.in_flight = None;
        self.display_state = PlayerLyricsDisplayState::Ready { lyrics };
        self.clear_document_and_cursor();
        self.reset_interaction_for_response_change();
        true
    }

    pub(crate) fn invalidate_for_music(&mut self, music_id: &MusicId) {
        if self.source_scope == LyricsSourceScope::Local
            && (self.display_state_matches_music(music_id)
                || self
                    .current_signature
                    .as_ref()
                    .is_some_and(|signature| &signature.music_id == music_id))
        {
            self.current_signature = None;
            self.in_flight = None;
            if !matches!(self.display_state, PlayerLyricsDisplayState::Ready { .. }) {
                self.display_state = PlayerLyricsDisplayState::Idle;
                self.clear_document_and_cursor();
                self.reset_interaction_for_response_change();
            }
        }
        self.cache.retain(|entry| {
            entry.signature.source_scope != LyricsSourceScope::Local
                || (&entry.key.requested_music_id != music_id
                    && &entry.key.resolved_music_id != music_id
                    && entry.signature.music_id != *music_id)
        });
    }

    fn display_state_matches_music(&self, music_id: &MusicId) -> bool {
        match &self.display_state {
            PlayerLyricsDisplayState::Loading { music_id: loading_id } => loading_id == music_id,
            PlayerLyricsDisplayState::Ready { lyrics } => {
                &lyrics.requested_music_id == music_id || &lyrics.resolved_music_id == music_id
            }
            PlayerLyricsDisplayState::Status {
                music_id: status_music_id,
                ..
            } => status_music_id == music_id,
            PlayerLyricsDisplayState::Idle => false,
        }
    }

    pub(crate) fn clear_remote_display(&mut self) {
        self.cache.clear();
        self.display_state = PlayerLyricsDisplayState::Idle;
        self.current_signature = None;
        self.in_flight = None;
        self.clear_document_and_cursor();
        self.reset_interaction_for_response_change();
    }

    pub(crate) fn force_retry(&mut self) {
        if let Some(signature) = &self.current_signature {
            self.cache
                .retain(|entry| entry.signature.music_id != signature.music_id);
        }
        self.current_signature = None;
        self.in_flight = None;
    }

    fn clear_page_mount_state(&mut self) {
        self.ui_mount = LyricsUiMount::default();
        self.layout = None;
        self.interaction.clear_programmatic_scroll();
    }

    fn mark_programmatic_scroll(&mut self, target_y: f32) {
        self.interaction.mark_programmatic_scroll(target_y);
    }

    fn consume_programmatic_scroll_change(&mut self) -> bool {
        self.interaction.consume_programmatic_scroll_change()
    }

    pub(crate) fn apply_response(
        &mut self,
        guard: &LyricsRequestGuard,
        lyrics: MusicLyrics,
        current_music_id: Option<&MusicId>,
        current_authority_revision: Option<u64>,
        current_epoch_snapshot: &LyricsEpochSnapshot,
    ) -> LyricsLanding {
        if guard.content_revision != self.content_revision
            || guard.generation != self.lyrics_request_generation
            || self.in_flight.as_ref() != Some(guard)
            || guard.source_scope != self.source_scope
        {
            return LyricsLanding::Discarded;
        }
        if current_music_id != Some(&guard.music_id) || current_music_id != Some(&lyrics.requested_music_id) {
            return LyricsLanding::Discarded;
        }
        if current_authority_revision != guard.control_authority_revision {
            self.clear_remote_display();
            return LyricsLanding::ClearedRemote;
        }
        if guard.source_scope == LyricsSourceScope::Local {
            if !guard.epoch_snapshot.compatible_for_landing(
                current_epoch_snapshot,
                lyrics.source_endpoint_id.as_deref(),
                lyrics.source_auth_epoch,
            ) {
                self.clear_remote_display();
                return LyricsLanding::ClearedRemote;
            }
            if let Some(endpoint_id) = lyrics.source_endpoint_id.as_deref() {
                let Some(source_auth_epoch) = lyrics.source_auth_epoch else {
                    self.clear_remote_display();
                    return LyricsLanding::ClearedRemote;
                };
                let current_epoch = current_epoch_snapshot.epoch_for(endpoint_id);
                let guard_epoch = guard.epoch_snapshot.epoch_for(endpoint_id);
                let source_epoch_matches = match (current_epoch, guard_epoch) {
                    (Some(epoch), _) | (_, Some(epoch)) => epoch == source_auth_epoch,
                    (None, None) => source_auth_epoch > 0,
                };
                if !source_epoch_matches {
                    self.clear_remote_display();
                    return LyricsLanding::ClearedRemote;
                }
            }
        }

        self.in_flight = None;
        let status = lyrics.status;
        if status == LyricsStatus::Synced || status == LyricsStatus::Plain {
            self.push_cache(guard, &lyrics);
            self.display_state = PlayerLyricsDisplayState::Ready { lyrics };
        } else if status == LyricsStatus::Unavailable
            && matches!(&self.display_state, PlayerLyricsDisplayState::Ready { lyrics } if lyrics.requested_music_id == guard.music_id)
        {
            // Keep the last known document when a refresh cannot read the source.
        } else {
            self.display_state = PlayerLyricsDisplayState::Status {
                music_id: guard.music_id.clone(),
                status,
            };
            self.clear_document_and_cursor();
            self.reset_interaction_for_response_change();
        }
        LyricsLanding::Applied
    }

    fn push_cache(&mut self, guard: &LyricsRequestGuard, lyrics: &MusicLyrics) {
        let signature = LyricsRequestSignature {
            content_revision: guard.content_revision,
            source_scope: guard.source_scope.clone(),
            music_id: guard.music_id.clone(),
            control_authority_revision: guard.control_authority_revision,
            epoch_snapshot: guard.epoch_snapshot.clone(),
        };
        let key = LyricsCacheKey {
            source_scope: guard.source_scope.clone(),
            requested_music_id: lyrics.requested_music_id.clone(),
            resolved_music_id: lyrics.resolved_music_id.clone(),
            content_hash: lyrics.content_hash.clone(),
            auth_epoch: guard.epoch_snapshot.max_epoch(),
            parser_version: PARSER_VERSION,
            model_version: MODEL_VERSION,
        };
        self.cache.retain(|entry| entry.key != key);
        self.cache.push_back(CachedLyricsEntry {
            signature,
            key,
            lyrics: lyrics.clone(),
        });
        while self.cache.len() > CACHE_CAPACITY {
            self.cache.pop_front();
        }
    }

    fn clear_document_and_cursor(&mut self) {
        self.document = None;
        self.cursor = None;
        self.word_position = None;
    }

    fn reset_interaction_for_response_change(&mut self) {
        self.interaction.reset_for_response_change();
    }

    fn sync_ready_projection(
        &mut self,
        position: Option<&PlaybackPosition>,
    ) -> Result<(bool, Option<LyricsCursorDelta>), &'static str> {
        let PlayerLyricsDisplayState::Ready { lyrics } = &self.display_state else {
            self.clear_document_and_cursor();
            return Ok((false, None));
        };
        let signature = self
            .current_signature
            .as_ref()
            .ok_or("ready lyrics require a request signature")?;
        let previous = self
            .document
            .as_ref()
            .filter(|document| document.matches_response(signature, lyrics));
        let same_response = previous.is_some();
        let total_ms = position
            .map(|p| p.total_ms)
            .or_else(|| previous.map(|doc| doc.total_ms))
            .unwrap_or(0);
        let document_changed = LyricsDocumentProjection::update(
            &mut self.document,
            &mut self.next_document_revision,
            signature,
            lyrics,
            total_ms,
        )?;
        if document_changed {
            if same_response {
                self.interaction.clear_programmatic_scroll();
            } else {
                self.ui_mount.reset_scroll = true;
            }
        }
        let cursor_delta = LyricsCursorProjection::update(
            &mut self.cursor,
            self.document.as_ref().expect("successful projection has a document"),
            position.map(|position| position.current_ms),
        );
        Ok((document_changed, cursor_delta))
    }

    fn pause_follow(&mut self, now_seconds: f32) -> bool {
        self.interaction.pause_follow(now_seconds)
    }

    fn resume_follow(&mut self) -> bool {
        self.interaction.resume_follow()
    }

    pub(super) fn follow_on_open(&mut self) {
        self.resume_follow();
        self.ui_mount.pending_scroll = true;
    }

    fn follow_active(&mut self, now_seconds: f32) -> bool {
        self.interaction.advance_deadline(now_seconds);
        self.interaction.follow_enabled
    }
}

pub(crate) fn lyric_blocks(lines: &[LyricLine], total_ms: u64) -> Vec<LyricsBlock> {
    let group_start = |line: &LyricLine| line.background_of_ms.unwrap_or(line.start_ms);
    let mut sorted = lines.to_vec();
    sorted.sort_by_key(group_start);
    let mut sorted = sorted.into_iter().peekable();
    let mut blocks = Vec::new();
    while let Some(first) = sorted.next() {
        let start_ms = group_start(&first);
        let mut lines = vec![first];
        while let Some(line) = sorted.next_if(|line| group_start(line) == start_ms) {
            lines.push(line);
        }
        let next = sorted
            .peek()
            .map(group_start)
            .or_else(|| (total_ms > start_ms).then_some(total_ms));
        let effective_end_ms = lines
            .iter()
            .filter(|line| line.background_of_ms.is_none())
            .filter_map(|line| line.end_ms)
            .chain(next)
            .min();
        blocks.push(LyricsBlock {
            start_ms,
            effective_end_ms,
            lines,
        });
    }
    blocks
}

pub(crate) fn active_block_at(blocks: &[LyricsBlock], position_ms: u64) -> Option<ActiveLyricsBlock> {
    let index = blocks.partition_point(|block| block.start_ms <= position_ms);
    let Some(index) = index.checked_sub(1) else {
        return (!blocks.is_empty()).then_some(ActiveLyricsBlock::BeforeFirst);
    };
    Some(
        if blocks[index].effective_end_ms.is_some_and(|end| position_ms >= end) {
            ActiveLyricsBlock::Interlude
        } else {
            ActiveLyricsBlock::Active(index)
        },
    )
}

pub(crate) fn lyrics_line_tone(block_index: usize, active_block: Option<ActiveLyricsBlock>) -> LyricsLineTone {
    let Some(ActiveLyricsBlock::Active(active_index)) = active_block else {
        return LyricsLineTone::Muted;
    };
    if block_index == active_index {
        LyricsLineTone::Active
    } else if block_index.abs_diff(active_index) == 1 {
        LyricsLineTone::Near
    } else if block_index.abs_diff(active_index) == 2 {
        LyricsLineTone::Soft
    } else {
        LyricsLineTone::Muted
    }
}

/// Query metadata is retained by the scheduled lyrics system; no display-state cache.
pub(crate) struct PlayerLyricsQueries {
    sections: QueryState<Entity, With<PlayerLyricsSection>>,
    content: QueryState<Entity, With<PlayerLyricsContent>>,
    presentation: QueryState<&'static Visibility, With<super::PlayerPageContent>>,
    translation_controls: QueryState<Entity, With<TranslationControl>>,
    follow_buttons: QueryState<
        (Entity, &'static mut Visibility, Has<bevy::ui::InteractionDisabled>),
        With<PlayerLyricsFollowButton>,
    >,
    viewports: QueryState<
        (
            Entity,
            Option<&'static ComputedNode>,
            Option<&'static UiGlobalTransform>,
            Option<&'static ScrollPosition>,
        ),
        With<PlayerLyricsViewport>,
    >,
    player_viewport: super::layout::PlayerViewportQueries,
}

impl FromWorld for PlayerLyricsQueries {
    fn from_world(world: &mut World) -> Self {
        Self {
            sections: world.query_filtered(),
            content: world.query_filtered(),
            presentation: world.query_filtered(),
            translation_controls: world.query_filtered(),
            follow_buttons: world.query_filtered(),
            viewports: world.query_filtered(),
            player_viewport: super::layout::PlayerViewportQueries::from_world(world),
        }
    }
}

fn lyrics_layout_metrics(width: f32, height: f32, scale_percent: u8) -> LyricsLayoutMetrics {
    // The page viewport chooses typography; the scroll pane only supplies its
    // measured follow target. Active and nearby lines retain the same geometry.
    let metrics = super::layout::ViewportMetrics::new(Vec2::new(width, height), scale_percent);
    let unit = metrics.unit;
    let type_unit = metrics.type_unit;
    let scaled_width = width * scale_percent as f32 / 100.0;
    let primary = if metrics.narrow {
        (scaled_width * 0.031).clamp(26.0 * unit, 47.0 * unit)
    } else {
        (scaled_width * 0.028).clamp(26.0 * type_unit, 40.0 * type_unit)
    };
    LyricsLayoutMetrics {
        line_min_height: primary * 1.5 + 20.0 * unit,
        line_gap: 4.0 * unit,
        primary_font_size: primary,
        translation_font_size: primary * 0.58,
    }
}

#[cfg(test)]
#[test]
fn fullscreen_lyrics_keep_viewport_proportions_across_display_scales() {
    // T0: logical typography ratio; actual CSS/font rendering and display
    // scaling are covered by the independent GUI comparison.
    let reference_size = Vec2::new(1920.0, 1080.0);
    let reference = lyrics_layout_metrics(reference_size.x, reference_size.y, 100);
    for (width, height) in [(3840.0, 2160.0), (1536.0, 864.0)] {
        let actual = lyrics_layout_metrics(width, height, 100);
        for (before, after) in [
            (reference.primary_font_size, actual.primary_font_size),
            (reference.translation_font_size, actual.translation_font_size),
            (reference.line_min_height, actual.line_min_height),
            (reference.line_gap, actual.line_gap),
        ] {
            assert!((before / reference_size.y - after / height).abs() < 0.0001);
        }
    }
}

pub(crate) fn sync_player_lyrics_page(world: &mut World, mut queries: Local<PlayerLyricsQueries>) {
    let has_page = queries.sections.iter(world).next().is_some();
    if !has_page {
        let now_seconds = world
            .get_resource::<Time<Real>>()
            .map(|time| time.elapsed_secs())
            .unwrap_or_default();
        let mut state = world.resource_mut::<PlayerLyricsState>();
        state.clear_page_mount_state();
        state.follow_active(now_seconds);
        return;
    }

    if world
        .get_resource::<CurrentZonePlaybackProjection>()
        .is_some_and(CurrentZonePlaybackProjection::retains_displayed_track)
    {
        // Keep the document, cursor and actual rows until the destination is
        // known. Seek context is still reconciled against the live entry.
        let now_seconds = world.resource::<Time<Real>>().elapsed_secs();
        if render_lyrics_with_queries(world, None, now_seconds, &mut queries) {
            let source = LyricsSourceScope::from_world(world);
            sync_lyrics_seek_context(world, &source);
        }
        return;
    }

    let projection = world.get_resource::<CurrentZonePlaybackProjection>();
    let current_state = projection.and_then(|projection| projection.snapshot());
    let music_id = current_state.and_then(|state| state.music_id.as_ref());
    let playing = current_state.and_then(|state| state.playback_state) == Some(PlaybackState::Playing);
    let projection_buffering = current_state
        .as_ref()
        .and_then(|state| state.playback_state)
        .is_some_and(|state| state == PlaybackState::Buffering);
    let (display_position, suppress_projection_fallback) = world
        .get_resource::<PlaybackDisplayClock>()
        .map(|clock| {
            let zone_matches = projection.is_some_and(|projection| clock.matches_projection(projection));
            let context = zone_matches.then(|| clock.position_context()).flatten();
            let suppress_projection_fallback = projection_buffering
                || (zone_matches
                    && (clock.last_anchor_reason() == Some(PlaybackDisplayAnchorReason::LocalSeekOptimistic)
                        || clock.awaiting_calibration()
                        || context
                            .as_ref()
                            .is_some_and(|context| context.playback_state == PlaybackState::Buffering)));
            let display_position = zone_matches.then(|| clock.cached_effective_position()).flatten();
            (display_position, suppress_projection_fallback)
        })
        .unwrap_or((None, projection_buffering));
    let position = lyrics_active_position(
        display_position,
        current_state.as_ref().and_then(|state| state.playback_position.clone()),
        suppress_projection_fallback,
    );
    let cache = world.resource::<PlayerStateCache>();
    let authority_revision = cache
        .control_authority_snapshot
        .as_ref()
        .map(|snapshot| snapshot.control_authority_revision);
    let source = LyricsSourceScope::from_world(world);
    let state = world.resource::<PlayerLyricsState>();
    match (music_id, lyrics_content_revision(world, &source)) {
        (Some(music_id), Some(revision)) => {
            if state.source_scope != source
                || state.content_revision != revision
                || !state.request_is_current(music_id, authority_revision, &cache.lyrics_auth_epochs_by_endpoint)
            {
                let epochs = lyrics_epochs_for_source(cache, &source);
                let music_id = music_id.clone();
                let mut state = world.resource_mut::<PlayerLyricsState>();
                state.bind_source(source.clone());
                state.content_revision = revision;
                if !state.apply_cached_if_available(&music_id, authority_revision, &epochs) {
                    let guard = state.begin_request(music_id, authority_revision, epochs);
                    request_lyrics(world, guard);
                }
            }
        }
        // Keep the same entry's document until a connected baseline is available.
        (Some(_), None) => {
            if state.source_scope != source {
                world.resource_mut::<PlayerLyricsState>().bind_source(source.clone());
            }
        }
        (None, _) => {
            if state.source_scope != source || !matches!(state.display_state, PlayerLyricsDisplayState::Idle) {
                let mut state = world.resource_mut::<PlayerLyricsState>();
                state.bind_source(source.clone());
                state.display_state = PlayerLyricsDisplayState::Idle;
                state.current_signature = None;
                state.in_flight = None;
                state.clear_document_and_cursor();
                state.reset_interaction_for_response_change();
            }
        }
    }

    let now_seconds = world.resource::<Time<Real>>().elapsed_secs();
    let mut state = world.resource_mut::<PlayerLyricsState>();
    state.word_position = position.as_ref().map(|p| (p.current_ms, playing));
    let projection_result = state.sync_ready_projection(position.as_ref());
    let cursor_delta = match projection_result {
        Ok((_, cursor_delta)) => cursor_delta,
        Err(reason) => {
            tracing::error!(
                stage = "sync_ready_projection",
                reason,
                "player lyrics projection sync failed"
            );
            return;
        }
    };
    if render_lyrics_with_queries(world, cursor_delta, now_seconds, &mut queries) {
        sync_lyrics_seek_context(world, &source);
    }
}

fn sync_lyrics_seek_context(world: &mut World, source: &LyricsSourceScope) {
    let state = world.resource::<PlayerLyricsState>();
    let Some(content) = state.ui_mount.content_entity else {
        return;
    };
    let next = (|| {
        let document = state.document.as_ref()?;
        let signature = &document.request_signature;
        let cache = world.resource::<PlayerStateCache>();
        let live_music_id = world
            .resource::<CurrentZonePlaybackProjection>()
            .snapshot()?
            .music_id
            .as_ref()?;
        let authority_revision = cache
            .control_authority_snapshot
            .as_ref()
            .map(|authority| authority.control_authority_revision);
        if !matches!(document.body, LyricsDocumentBody::Synced(_))
            || state.current_signature.as_ref() != Some(signature)
            || signature.source_scope != *source
            || &signature.music_id != live_music_id
            || &document.requested_music_id != live_music_id
            || signature.control_authority_revision != authority_revision
        {
            return None;
        }
        Some(PlayerLyricsSeekContext {
            document_revision: document.revision,
            gesture: PlaybackSeekGesture::capture(cache, document.total_ms)?,
        })
    })();
    let seekable = next.is_some();
    if let Some(mut classes) = world.get_mut::<ClassList>(content)
        && classes.contains("is-seekable") != seekable
    {
        if seekable {
            classes.add("is-seekable");
        } else {
            classes.remove("is-seekable");
        }
    }
    let previous = world.get::<PlayerLyricsSeekContext>(content);
    match next {
        Some(next) => {
            // Entry/input can change while the same music document stays mounted.
            // Derive from the current snapshot, independent of intervening ticks.
            if previous.is_none_or(|previous| {
                previous.document_revision != next.document_revision
                    || previous.gesture.guard != next.gesture.guard
                    || previous.gesture.entry != next.gesture.entry
                    || previous.gesture.total_ms != next.gesture.total_ms
            }) && let Ok(mut entity) = world.get_entity_mut(content)
            {
                entity.insert(next);
            }
        }
        None if previous.is_some() => {
            if let Ok(mut entity) = world.get_entity_mut(content) {
                entity.remove::<PlayerLyricsSeekContext>();
            }
        }
        None => {}
    }
}

fn on_player_lyrics_row_activate(
    event: On<TapActivate>,
    rows: Query<(&PlayerLyricsRowSeek, &ChildOf), With<PlayerLyricsLine>>,
    contents: Query<&PlayerLyricsSeekContext, With<PlayerLyricsContent>>,
    state: Res<PlayerLyricsState>,
    projection: Res<CurrentZonePlaybackProjection>,
    cache: Res<PlayerStateCache>,
    mut clock: ResMut<PlaybackDisplayClock>,
    time: Res<Time<Real>>,
    mut commands: Commands,
) {
    let Ok((row, parent)) = rows.get(event.entity) else {
        return;
    };
    let Ok(context) = contents.get(row.content) else {
        return;
    };
    if parent.parent() != row.content
        || state.ui_mount.content_entity != Some(row.content)
        || state.document.as_ref().map(|document| document.revision) != Some(row.document_revision)
        || context.document_revision != row.document_revision
    {
        return;
    }
    super::commit_player_seek_position(
        &mut commands,
        &projection,
        &cache,
        &mut clock,
        &time,
        Some(&context.gesture),
        row.start_ms,
    );
}

fn lyrics_active_position(
    display_clock_position: Option<PlaybackPosition>,
    projection_position: Option<PlaybackPosition>,
    suppress_projection_fallback: bool,
) -> Option<PlaybackPosition> {
    display_clock_position.or_else(|| (!suppress_projection_fallback).then_some(projection_position).flatten())
}

fn request_lyrics(world: &mut World, guard: LyricsRequestGuard) {
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let lyrics = guard
            .source_scope
            .lyrics(&ivk, guard.music_id.clone())
            .await
            .unwrap_or_else(|_| MusicLyrics::unavailable(guard.music_id.clone()));
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let current_music_id = world
                .get_resource::<CurrentZonePlaybackProjection>()
                .and_then(|projection| projection.snapshot().and_then(|state| state.music_id.as_ref()).cloned());
            let current_authority_revision = world
                .resource::<PlayerStateCache>()
                .control_authority_snapshot
                .as_ref()
                .map(|snapshot| snapshot.control_authority_revision);
            let cache = world.resource::<PlayerStateCache>();
            let source = LyricsSourceScope::from_world(world);
            let epoch_snapshot = lyrics_epochs_for_source(cache, &source);
            let Some(content_revision) = lyrics_content_revision(world, &source) else {
                return;
            };
            let mut state = world.resource_mut::<PlayerLyricsState>();
            state.content_revision = content_revision;
            state.bind_source(source);
            let _ = state.apply_response(
                &guard,
                lyrics,
                current_music_id.as_ref(),
                current_authority_revision,
                &epoch_snapshot,
            );
        });
        Ok(cq)
    }));
}

fn lyrics_content_revision(world: &World, source: &LyricsSourceScope) -> Option<LyricsContentRevision> {
    let lyrics = world
        .get_resource::<CurrentZonePlaybackProjection>()
        .and_then(|projection| projection.snapshot())
        .and_then(|player| player.lyrics_revision)
        .unwrap_or_default();
    let observation = match source {
        LyricsSourceScope::Local => 0,
        LyricsSourceScope::Shared { entry, .. } => world
            .resource::<PlayerStateCache>()
            .current_shared_observation_generation(&entry.target)?,
        LyricsSourceScope::Input { .. } | LyricsSourceScope::Unavailable => return None,
    };
    Some(LyricsContentRevision { lyrics, observation })
}

fn lyrics_epochs_for_source(cache: &PlayerStateCache, source: &LyricsSourceScope) -> LyricsEpochSnapshot {
    if *source == LyricsSourceScope::Local {
        LyricsEpochSnapshot::from_map(&cache.lyrics_auth_epochs_by_endpoint)
    } else {
        // Upstream permissions are checked by the host. Local pairing events
        // must not invalidate a shared entry's adopted display.
        LyricsEpochSnapshot { values: Vec::new() }
    }
}

pub(crate) fn on_music_metadata_updated_for_lyrics(ev: On<MusicMetadataUpdated>, mut state: ResMut<PlayerLyricsState>) {
    for meta in &ev.0.metas {
        state.invalidate_for_music(&meta.id);
    }
    for route in &ev.0.redirects {
        state.invalidate_for_music(&route.previous_id);
        state.invalidate_for_music(&route.effective_id);
    }
}

pub(crate) fn on_lyrics_auth_epoch_changed_for_player_page(
    ev: On<LyricsAuthEpochChanged>,
    mut state: ResMut<PlayerLyricsState>,
) {
    if state.source_scope != LyricsSourceScope::Local {
        return;
    }
    if state
        .current_signature
        .as_ref()
        .and_then(|signature| signature.epoch_snapshot.epoch_for(&ev.0.endpoint_id))
        .is_some_and(|epoch| epoch >= ev.0.epoch)
    {
        return;
    }
    let affected = matches!(&state.display_state, PlayerLyricsDisplayState::Ready { lyrics }
        if lyrics.source_endpoint_id.as_deref() == Some(ev.0.endpoint_id.as_str())
            && lyrics.source_auth_epoch.is_none_or(|epoch| epoch < ev.0.epoch));
    if affected {
        state.clear_remote_display();
    }
    state.force_retry();
}

pub(crate) fn on_player_lyrics_retry_requested(
    _ev: On<PlayerLyricsRetryRequested>,
    mut state: ResMut<PlayerLyricsState>,
) {
    state.force_retry();
}

fn return_to_viewport(source: Entity, viewport: Entity, focus: Option<ResMut<bevy::input_focus::InputFocus>>) {
    if let Some(mut focus) = focus
        && focus.get() == Some(source)
    {
        focus.set(viewport, bevy::input_focus::FocusCause::Navigated);
    }
}

pub(crate) fn on_player_lyrics_resume_follow_requested(
    ev: On<TapActivate>,
    focus: Option<ResMut<bevy::input_focus::InputFocus>>,
    mut state: ResMut<PlayerLyricsState>,
    viewports: Query<Entity, With<PlayerLyricsViewport>>,
    mut commands: Commands,
) {
    if state.resume_follow() {
        if let Ok(entity) = viewports.single() {
            return_to_viewport(ev.entity, entity, focus);
            commands.trigger(ui_widget::StopScroll { entity });
        }
        state.ui_mount.pending_scroll = true;
    }
}

pub(crate) fn on_player_lyrics_user_scroll(
    ev: On<ui_widget::Scroll>,
    time: Res<Time<Real>>,
    mut state: ResMut<PlayerLyricsState>,
) {
    if matches!(
        ev.source,
        ui_widget::ScrollSource::Wheel | ui_widget::ScrollSource::Touch
    ) {
        state.pause_follow(time.elapsed_secs());
    }
}

pub(crate) fn observe_lyrics_manual_scroll(
    time: Res<Time<Real>>,
    mut state: ResMut<PlayerLyricsState>,
    scroll_q: Query<Ref<ScrollPosition>, With<PlayerLyricsViewport>>,
) {
    for scroll in &scroll_q {
        if !scroll.is_changed() || scroll.is_added() {
            continue;
        }
        if state.consume_programmatic_scroll_change() {
            continue;
        }
        state.pause_follow(time.elapsed_secs());
    }
}

fn update_follow(world: &mut World, now_seconds: f32) -> bool {
    use bevy::input_focus::{InputFocus, InputFocusVisible};

    let playing = world
        .get_resource::<CurrentZonePlaybackProjection>()
        .is_none_or(|projection| {
            projection.snapshot().and_then(|state| state.playback_state) == Some(PlaybackState::Playing)
        });
    let reading = world
        .get_resource::<InputFocus>()
        .and_then(InputFocus::get)
        .is_some_and(|entity| {
            world.get::<PlayerLyricsFollowButton>(entity).is_some()
                || (world.get::<PlayerLyricsLine>(entity).is_some()
                    && world
                        .get_resource::<InputFocusVisible>()
                        .is_some_and(|visible| visible.0))
        });
    let mut state = world.resource_mut::<PlayerLyricsState>();
    let interaction = &mut state.interaction;
    if reading && interaction.follow_enabled {
        interaction.follow_enabled = false;
    }
    if interaction.follow_enabled {
        return false;
    }
    if !playing || reading {
        // Restart the full delay when playback resumes or keyboard focus leaves.
        interaction.follow_paused_until_seconds = None;
        return false;
    }
    if interaction.follow_paused_until_seconds.is_none() {
        interaction.pause_follow(now_seconds);
    }
    interaction.advance_deadline(now_seconds)
}

fn render_lyrics_with_queries(
    world: &mut World,
    cursor_delta: Option<LyricsCursorDelta>,
    now_seconds: f32,
    queries: &mut PlayerLyricsQueries,
) -> bool {
    // The cover preview reads the document and cursor directly. Mount full
    // rows only when opened, retaining existing rows across pane changes.
    let lyrics_visible = world
        .get_resource::<super::PlayerPagePaneState>()
        .is_none_or(|pane| pane.active == super::PlayerPagePane::Lyrics);
    if !lyrics_visible
        || queries
            .presentation
            .iter(world)
            .any(|visibility| *visibility == Visibility::Hidden)
    {
        if cursor_delta.is_some() && world.resource::<PlayerLyricsState>().layout.is_some() {
            world.resource_mut::<PlayerLyricsState>().layout = None;
        }
        return false;
    }
    let page_size = queries.player_viewport.size(world);
    let view_size = queries
        .viewports
        .iter(world)
        .filter_map(|(_, node, _, _)| node.map(|n| n.size() * n.inverse_scale_factor))
        .find(|size| size.x > 0.0 && size.y > 0.0)
        .or(page_size)
        .unwrap_or(Vec2::new(1200.0, 900.0));
    let typography_size = page_size.unwrap_or(view_size);
    let scale_percent = world
        .get_resource::<super::preferences::Preferences>()
        .map_or(100, |preferences| {
            super::layout::ViewportMetrics::scale_percent(typography_size, preferences.value)
        });
    let metrics = lyrics_layout_metrics(typography_size.x, typography_size.y, scale_percent);
    let content_entity = queries.content.iter(world).next();
    let Some(content_entity) = content_entity else {
        world.resource_mut::<PlayerLyricsState>().clear_page_mount_state();
        return false;
    };
    let remounted = {
        let mut state = world.resource_mut::<PlayerLyricsState>();
        if state.ui_mount.content_entity == Some(content_entity) {
            false
        } else {
            state.ui_mount = LyricsUiMount {
                content_entity: Some(content_entity),
                ..Default::default()
            };
            state.layout = None;
            state.interaction.clear_programmatic_scroll();
            true
        }
    };
    let layout_changed = {
        let mut state = world.resource_mut::<PlayerLyricsState>();
        LyricsLayoutProjection::update(&mut state.layout, metrics, remounted)
    };
    let desired_display = {
        let state = world.resource::<PlayerLyricsState>();
        lyrics_applied_display(&state.display_state, state.document.as_ref())
    };
    let should_rebuild = {
        let state = world.resource::<PlayerLyricsState>();
        state.ui_mount.applied_display.as_ref() != Some(&desired_display)
    };

    if should_rebuild {
        let i18n = world.resource::<I18n>().clone();
        let reset_scroll = world.resource::<PlayerLyricsState>().ui_mount.reset_scroll
            || !matches!(desired_display, LyricsAppliedDisplay::Document(_));
        if reset_scroll && let Some((entity, _, _, Some(scroll))) = queries.viewports.iter(world).next() {
            let position = scroll.0;
            world.commands().trigger(ui_widget::StopScroll { entity });
            set_lyrics_scroll_y(world, entity, position, 0.0);
        }
        world.resource_scope(|world, mut state: Mut<PlayerLyricsState>| {
            state.ui_mount = replace_lyrics_content(
                world,
                content_entity,
                &state.display_state,
                state.document.as_ref(),
                state.cursor,
                i18n,
                metrics,
            );
        });
    } else if layout_changed {
        // A layout pass also reconciles the current line and its neighbours.
        apply_layout_delta(world, metrics);
    } else if let Some(delta) = cursor_delta.as_ref() {
        apply_cursor_delta(world, delta, metrics);
    }

    let translation_changed = translation::apply(world, queries, should_rebuild);
    let follow_resumed = update_follow(world, now_seconds);
    let browsing = !world.resource::<PlayerLyricsState>().interaction.follow_enabled;
    if let Some(mut classes) = world.get_mut::<ClassList>(content_entity)
        && classes.contains("is-browsing") != browsing
    {
        if browsing {
            classes.add("is-browsing");
        } else {
            classes.remove("is-browsing");
        }
    }
    if let Some(until) = world
        .resource::<PlayerLyricsState>()
        .interaction
        .follow_paused_until_seconds
    {
        let at = world.resource::<Time<Real>>().startup() + std::time::Duration::from_secs_f32(until);
        if let Some(mut demand) = world.get_resource_mut::<ui_widget::UiUpdateDemand>() {
            demand.wake_at(at);
        }
    }
    {
        let mut state = world.resource_mut::<PlayerLyricsState>();
        if !state.ui_mount.pending_scroll
            && (should_rebuild
                || remounted
                || layout_changed
                || cursor_delta.is_some()
                || follow_resumed
                || translation_changed)
        {
            state.ui_mount.pending_scroll = true;
        }
    }
    sync_follow_button(world, queries);
    // Layout and text measurement run after Update. Keep the request pending
    // until the next frame instead of centering against yesterday's geometry.
    if !layout_changed && !should_rebuild && !translation_changed && cursor_delta.is_none() {
        apply_pending_lyrics_scroll(world, queries);
    }
    true
}

fn lyrics_computed_scroll_target_y(
    viewport_computed: &ComputedNode,
    viewport_transform: &UiGlobalTransform,
    line_computed: &ComputedNode,
    line_transform: &UiGlobalTransform,
) -> Option<f32> {
    if viewport_computed.size().y <= 0.0 || viewport_computed.content_size().y <= 0.0 || line_computed.size().y <= 0.0 {
        return None;
    }
    let viewport_scale_inv = viewport_computed.inverse_scale_factor();
    let content_inset = viewport_computed.content_inset();
    let viewport_height =
        (viewport_computed.size().y - content_inset.min_inset.y - content_inset.max_inset.y) * viewport_scale_inv;
    let viewport_content_height = viewport_computed.content_size().y * viewport_scale_inv;
    let viewport_content_start =
        viewport_transform.translation.y - viewport_computed.size().y * 0.5 + content_inset.min_inset.y;
    let current_scroll = viewport_computed.scroll_position.y;
    let scale_inv = line_computed.inverse_scale_factor();
    let line_start = line_transform.translation.y - line_computed.size().y * 0.5;
    let line_height = line_computed.size().y * scale_inv;
    let line_center_in_content = (line_start - viewport_content_start + current_scroll) * scale_inv + line_height * 0.5;
    let target = line_center_in_content - viewport_height * 0.5;
    let max_scroll = (viewport_content_height - viewport_height).max(0.0);
    Some(target.clamp(0.0, max_scroll))
}

fn apply_pending_lyrics_scroll(world: &mut World, queries: &mut PlayerLyricsQueries) {
    let (active_block, line_entity) = {
        let state = world.resource::<PlayerLyricsState>();
        if !state.ui_mount.pending_scroll || !state.interaction.follow_enabled {
            return;
        }
        let active_block = state.cursor.and_then(|cursor| cursor.active_block);
        let line_entity = match active_block {
            Some(ActiveLyricsBlock::Active(index)) => state
                .ui_mount
                .lines
                .get(index)
                .filter(|line| line.block_index == index)
                .map(|line| line.line),
            _ => None,
        };
        (active_block, line_entity)
    };
    if !matches!(
        active_block,
        Some(ActiveLyricsBlock::BeforeFirst | ActiveLyricsBlock::Active(_))
    ) {
        world.resource_mut::<PlayerLyricsState>().ui_mount.pending_scroll = false;
        return;
    }

    let Some((viewport_entity, viewport_computed, viewport_transform, scroll)) = queries.viewports.iter(world).next()
    else {
        return;
    };
    let position = scroll.map(|scroll| scroll.0).unwrap_or(Vec2::ZERO);
    let target_y = if active_block == Some(ActiveLyricsBlock::BeforeFirst) {
        0.0
    } else {
        if viewport_computed.is_none_or(|node| node.size().y <= 0.0) {
            // A retained viewport can carry an offset from its last reveal.
            // Clear that offset before the first visible layout clamps it.
            set_lyrics_scroll_y(world, viewport_entity, position, 0.0);
            return;
        }
        let Some(line) = line_entity.and_then(|entity| world.get_entity(entity).ok()) else {
            clear_invalid_ui_mount(world);
            return;
        };
        let (Some(viewport), Some(viewport_transform), Some(line), Some(line_transform)) = (
            viewport_computed,
            viewport_transform,
            line.get::<ComputedNode>(),
            line.get::<UiGlobalTransform>(),
        ) else {
            return;
        };
        let Some(target) = lyrics_computed_scroll_target_y(viewport, viewport_transform, line, line_transform) else {
            return;
        };
        target
    };
    set_lyrics_scroll_y(world, viewport_entity, position, target_y);
    world.resource_mut::<PlayerLyricsState>().ui_mount.pending_scroll = false;
}

fn set_lyrics_scroll_y(world: &mut World, viewport_entity: Entity, mut position: Vec2, target_y: f32) {
    if (position.y - target_y).abs() > 0.5 {
        position.y = target_y;
        world
            .commands()
            .entity(viewport_entity)
            .insert(ScrollPosition(position));
        world
            .resource_mut::<PlayerLyricsState>()
            .mark_programmatic_scroll(target_y);
    }
}

fn lyrics_applied_display(
    display: &PlayerLyricsDisplayState,
    document: Option<&LyricsDocumentProjection>,
) -> LyricsAppliedDisplay {
    match display {
        PlayerLyricsDisplayState::Idle => LyricsAppliedDisplay::Idle,
        PlayerLyricsDisplayState::Loading { music_id } => LyricsAppliedDisplay::Loading {
            music_id: music_id.clone(),
        },
        PlayerLyricsDisplayState::Status { music_id, status } => LyricsAppliedDisplay::Status {
            music_id: music_id.clone(),
            status: *status,
        },
        PlayerLyricsDisplayState::Ready { lyrics } => document
            .map(|document| LyricsAppliedDisplay::Document(document.revision))
            .unwrap_or_else(|| LyricsAppliedDisplay::Loading {
                music_id: lyrics.requested_music_id.clone(),
            }),
    }
}

fn replace_lyrics_content(
    world: &mut World,
    content_entity: Entity,
    display: &PlayerLyricsDisplayState,
    document: Option<&LyricsDocumentProjection>,
    cursor: Option<LyricsCursorProjection>,
    i18n: I18n,
    metrics: LyricsLayoutMetrics,
) -> LyricsUiMount {
    if world.get_entity(content_entity).is_err() {
        return LyricsUiMount::default();
    }
    world.entity_mut(content_entity).despawn_children();
    let applied_display = lyrics_applied_display(display, document);
    let mut lines = Vec::new();
    match display {
        PlayerLyricsDisplayState::Ready { .. } => match document.map(|document| (&document.body, document.revision)) {
            Some((LyricsDocumentBody::Synced(blocks), revision)) => {
                for (index, block) in blocks.iter().enumerate() {
                    let tone = lyrics_line_tone(index, cursor.and_then(|cursor| cursor.active_block));
                    let start_ms = block.start_ms;
                    let line = spawn_synced_block(world, content_entity, index, block, tone, metrics);
                    world.entity_mut(line.line).insert(PlayerLyricsRowSeek {
                        content: content_entity,
                        document_revision: revision,
                        start_ms,
                    });
                    lines.push(line);
                }
            }
            Some((LyricsDocumentBody::Plain(text), _)) => {
                world.spawn((plain_text_bundle(text.clone(), metrics), ChildOf(content_entity)));
            }
            None => {
                world.spawn((
                    status_text_bundle(i18n.t("player-lyrics-loading")),
                    ChildOf(content_entity),
                ));
            }
        },
        PlayerLyricsDisplayState::Loading { .. } => {
            world.spawn((
                status_text_bundle(i18n.t("player-lyrics-loading")),
                ChildOf(content_entity),
            ));
        }
        PlayerLyricsDisplayState::Status { status, .. } => {
            world.spawn((
                status_text_bundle(i18n.t(lyrics_status_i18n_key(*status))),
                ChildOf(content_entity),
            ));
            if matches!(
                status,
                LyricsStatus::PermissionDenied | LyricsStatus::Unavailable | LyricsStatus::ParseFailed
            ) {
                world.spawn((
                    retry_button_bundle(i18n.t("player-lyrics-retry")),
                    ChildOf(content_entity),
                ));
            }
        }
        PlayerLyricsDisplayState::Idle => {
            world.spawn((
                status_text_bundle(i18n.t("player-lyrics-empty")),
                ChildOf(content_entity),
            ));
        }
    }
    LyricsUiMount {
        content_entity: Some(content_entity),
        applied_display: Some(applied_display),
        lines,
        pending_scroll: true,
        reset_scroll: false,
        translation: default(),
    }
}

fn spawn_synced_block(
    world: &mut World,
    content_entity: Entity,
    block_index: usize,
    block: &LyricsBlock,
    tone: LyricsLineTone,
    metrics: LyricsLayoutMetrics,
) -> LyricsLineEntities {
    let style = lyrics_line_style(tone, metrics);
    let line = world
        .spawn((
            PlayerLyricsLine,
            Button,
            bevy::picking::hover::Hovered::default(),
            bevy::input_focus::tab_navigation::TabIndex(0),
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::FlexStart,
                justify_content: JustifyContent::Center,
                min_height: Val::Px(metrics.line_min_height),
                row_gap: Val::Px(metrics.line_gap),
                width: Val::Percent(100.0),
                flex_shrink: 0.0,
                ..default()
            },
            ClassList::new(style.line_class),
            ChildOf(content_entity),
        ))
        .observe(on_player_lyrics_row_activate)
        .id();
    world.spawn((
        Node::default(),
        ClassList::new("lyrics-indicator"),
        Pickable::IGNORE,
        ChildOf(line),
    ));
    let mut primary = Vec::new();
    let mut translations = Vec::new();
    for (index, lyric_line) in block.lines.iter().enumerate() {
        primary.push(spawn_primary_lyrics_text(
            world,
            line,
            lyric_line.text.clone(),
            style.clone(),
        ));
        if let Some(other) = lyric_line.translation.as_ref().filter(|s| !s.is_empty()) {
            translations.push(spawn_translation_lyrics_text(world, line, other.clone(), style.clone()));
        }
        if translation::has_variant(lyric_line) {
            let text = spawn_translation_lyrics_text(world, line, String::new(), style.clone());
            world.entity_mut(text).insert(translation::Slot(index));
            translations.push(text);
        }
    }
    LyricsLineEntities {
        block_index,
        line,
        primary,
        translations,
    }
}

fn spawn_primary_lyrics_text(world: &mut World, line_entity: Entity, text: String, style: LyricsLineStyle) -> Entity {
    let base = (
        PlayerLyricsPrimaryText,
        Typeface::Lyrics,
        Text::new(text),
        lyrics_font_style(style.primary_font_size, style.weight),
        LineHeight::RelativeToFont(1.45),
        ClassList::new(style.primary_class),
    );
    let wrapper = world
        .spawn((
            Node {
                display: Display::Flex,
                justify_content: JustifyContent::FlexStart,
                width: Val::Percent(100.0),
                ..default()
            },
            ChildOf(line_entity),
        ))
        .id();
    world
        .spawn((
            base,
            TextLayout::justify(Justify::Left),
            Node::default(),
            ChildOf(wrapper),
        ))
        .id()
}

fn spawn_translation_lyrics_text(
    world: &mut World,
    line_entity: Entity,
    text: String,
    style: LyricsLineStyle,
) -> Entity {
    let base = (
        PlayerLyricsTranslationText,
        Text::new(text),
        lyrics_font_style(style.translation_font_size, style.weight),
        LineHeight::RelativeToFont(1.35),
        ClassList::new(style.translation_class),
    );
    let wrapper = world
        .spawn((
            Node {
                display: Display::Flex,
                justify_content: JustifyContent::FlexStart,
                width: Val::Percent(100.0),
                ..default()
            },
            ChildOf(line_entity),
        ))
        .id();
    world
        .spawn((
            base,
            TextLayout::justify(Justify::Left),
            Node::default(),
            ChildOf(wrapper),
        ))
        .id()
}

#[derive(Clone)]
struct LyricsLineStyle {
    line_class: &'static str,
    primary_class: &'static str,
    translation_class: &'static str,
    primary_font_size: f32,
    translation_font_size: f32,
    weight: FontWeight,
}

fn lyrics_line_style(tone: LyricsLineTone, metrics: LyricsLayoutMetrics) -> LyricsLineStyle {
    let (line_class, primary_class, translation_class) = match tone {
        LyricsLineTone::Active => (
            "lyrics-line lyrics-active",
            "lyrics-primary lyrics-active",
            "lyrics-translation lyrics-active",
        ),
        LyricsLineTone::Near => (
            "lyrics-line lyrics-near",
            "lyrics-primary lyrics-near",
            "lyrics-translation lyrics-near",
        ),
        LyricsLineTone::Soft => (
            "lyrics-line lyrics-soft",
            "lyrics-primary lyrics-soft",
            "lyrics-translation lyrics-soft",
        ),
        LyricsLineTone::Muted => (
            "lyrics-line lyrics-muted",
            "lyrics-primary lyrics-muted",
            "lyrics-translation lyrics-muted",
        ),
    };
    LyricsLineStyle {
        line_class,
        primary_class,
        translation_class,
        primary_font_size: metrics.primary_font_size,
        translation_font_size: metrics.translation_font_size,
        weight: if tone == LyricsLineTone::Active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        },
    }
}

fn plain_text_bundle(text: String, metrics: LyricsLayoutMetrics) -> impl Bundle {
    (
        PlayerLyricsPlainText,
        Typeface::Lyrics,
        Text::new(text),
        lyrics_font_style(metrics.primary_font_size, FontWeight::NORMAL),
        Node::default(),
        ClassList::new("lyrics-plain"),
    )
}

fn status_text_bundle(text: String) -> impl Bundle {
    (Text::new(text), Node::default(), ClassList::new("lyrics-status"))
}

fn retry_button_bundle(label: String) -> impl Bundle {
    (
        Button,
        Node::default(),
        bevy::input_focus::tab_navigation::TabIndex(0),
        bevy::picking::hover::Hovered::default(),
        ClassList::new("button soft lyrics-action"),
        observe(
            |ev: On<TapActivate>,
             focus: Option<ResMut<bevy::input_focus::InputFocus>>,
             viewports: Query<Entity, With<PlayerLyricsViewport>>,
             mut commands: Commands| {
                // The scroll owner survives loading, success and error replacements.
                if let Ok(viewport) = viewports.single() {
                    return_to_viewport(ev.entity, viewport, focus);
                }
                commands.trigger(PlayerLyricsRetryRequested);
            },
        ),
        children![(Text::new(label), Node::default(), ClassList::new("button-label"))],
    )
}

fn apply_cursor_delta(world: &mut World, delta: &LyricsCursorDelta, metrics: LyricsLayoutMetrics) {
    world.resource_scope(|world, mut state: Mut<PlayerLyricsState>| {
        let active = state.cursor.and_then(|cursor| cursor.active_block);
        let mut mapping_invalid = false;
        for block_index in &delta.affected_blocks {
            let Some(line) = state
                .ui_mount
                .lines
                .get(*block_index)
                .filter(|line| line.block_index == *block_index)
            else {
                continue;
            };
            if !apply_line_projection(world, line, active, metrics, false) {
                mapping_invalid = true;
                break;
            }
        }
        if mapping_invalid {
            clear_invalid_ui_mount_state(&mut state);
        }
    });
}

fn apply_layout_delta(world: &mut World, metrics: LyricsLayoutMetrics) {
    world.resource_scope(|world, mut state: Mut<PlayerLyricsState>| {
        let Some(content) = state.ui_mount.content_entity else {
            return;
        };
        if world.get::<Node>(content).is_none() {
            clear_invalid_ui_mount_state(&mut state);
            return;
        }
        let plain: Vec<Entity> = world
            .query_filtered::<(Entity, &ChildOf), With<PlayerLyricsPlainText>>()
            .iter(world)
            .filter_map(|(entity, parent)| (parent.parent() == content).then_some(entity))
            .collect();
        for entity in plain {
            apply_lyrics_font_style(world, entity, metrics.primary_font_size, FontWeight::NORMAL);
        }
        let active = state.cursor.and_then(|cursor| cursor.active_block);
        let mut mapping_invalid = false;
        for line in &state.ui_mount.lines {
            if !apply_line_projection(world, line, active, metrics, true) {
                mapping_invalid = true;
                break;
            }
        }
        if mapping_invalid {
            clear_invalid_ui_mount_state(&mut state);
        }
    });
}

fn apply_line_projection(
    world: &mut World,
    entities: &LyricsLineEntities,
    active: Option<ActiveLyricsBlock>,
    metrics: LyricsLayoutMetrics,
    apply_layout: bool,
) -> bool {
    if world.get_entity(entities.line).is_err() {
        return false;
    }
    let style = lyrics_line_style(lyrics_line_tone(entities.block_index, active), metrics);
    if apply_layout {
        let Some(mut node) = world.get_mut::<Node>(entities.line) else {
            return false;
        };
        let min_height = Val::Px(metrics.line_min_height);
        if node.min_height != min_height {
            node.min_height = min_height;
        }
        let row_gap = Val::Px(metrics.line_gap);
        if node.row_gap != row_gap {
            node.row_gap = row_gap;
        }
    }
    apply_lyrics_classes(world, entities.line, style.line_class);
    for entity in &entities.primary {
        if world.get_entity(*entity).is_err() {
            return false;
        }
        apply_lyrics_text_style(
            world,
            *entity,
            style.primary_font_size,
            style.weight,
            style.primary_class,
        );
    }
    for entity in &entities.translations {
        if world.get_entity(*entity).is_err() {
            return false;
        }
        apply_lyrics_text_style(
            world,
            *entity,
            style.translation_font_size,
            style.weight,
            style.translation_class,
        );
    }
    true
}

fn clear_invalid_ui_mount(world: &mut World) {
    let mut state = world.resource_mut::<PlayerLyricsState>();
    clear_invalid_ui_mount_state(&mut state);
}

fn clear_invalid_ui_mount_state(state: &mut PlayerLyricsState) {
    state.ui_mount = LyricsUiMount::default();
    state.layout = None;
    state.interaction.clear_programmatic_scroll();
}

fn sync_follow_button(world: &mut World, queries: &mut PlayerLyricsQueries) {
    let should_show = {
        let state = world.resource::<PlayerLyricsState>();
        !state.interaction.follow_enabled
            && matches!(
                state.cursor.and_then(|cursor| cursor.active_block),
                Some(ActiveLyricsBlock::Active(_))
            )
    };
    let Ok((button, mut visibility, disabled)) = queries.follow_buttons.single_mut(world) else {
        return;
    };
    visibility.set_if_neq(if should_show {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    });
    if should_show && disabled {
        world.entity_mut(button).remove::<bevy::ui::InteractionDisabled>();
    } else if !should_show && !disabled {
        world.entity_mut(button).insert(bevy::ui::InteractionDisabled);
    }
}

// Flair owns size, weight and colour. Typography supplies the family independently.
fn lyrics_font_style(font_size: f32, weight: FontWeight) -> InlineStyle {
    let mut style = InlineStyle::default();
    style.set("font-size", format!("{font_size}px"));
    style.set("font-weight", weight.0.to_string());
    style
}

fn apply_lyrics_font_style(world: &mut World, entity: Entity, font_size: f32, weight: FontWeight) {
    let mut next = world.get::<InlineStyle>(entity).cloned().unwrap_or_default();
    next.set("font-size", format!("{font_size}px"));
    next.set("font-weight", weight.0.to_string());
    if world.get::<InlineStyle>(entity) != Some(&next) {
        world.commands().entity(entity).insert(next);
    }
}

fn apply_lyrics_classes(world: &mut World, entity: Entity, classes: &str) {
    let next = ClassList::new(classes);
    if world.get::<ClassList>(entity) != Some(&next) {
        world.commands().entity(entity).insert(next);
    }
}

fn apply_lyrics_text_style(world: &mut World, entity: Entity, font_size: f32, weight: FontWeight, classes: &str) {
    apply_lyrics_font_style(world, entity, font_size, weight);
    apply_lyrics_classes(world, entity, classes);
}

pub(crate) fn lyrics_status_i18n_key(status: LyricsStatus) -> &'static str {
    match status {
        LyricsStatus::Synced => "player-lyrics-synced",
        LyricsStatus::Plain => "player-lyrics-plain",
        LyricsStatus::Empty => "player-lyrics-empty",
        LyricsStatus::ParseFailed => "player-lyrics-parse-failed",
        LyricsStatus::PermissionDenied => "player-lyrics-permission-denied",
        LyricsStatus::Unsupported => "player-lyrics-unsupported",
        LyricsStatus::Unavailable => "player-lyrics-unavailable",
    }
}

#[cfg(test)]
pub(super) mod tests {
    use bevy::window::WindowResolution;
    use uuid::Uuid;

    use super::*;

    fn render_lyrics_if_needed(world: &mut World, delta: Option<LyricsCursorDelta>, seconds: f32) {
        let mut queries = PlayerLyricsQueries::from_world(world);
        render_lyrics_with_queries(world, delta, seconds, &mut queries);
    }

    fn music_id(value: u128) -> MusicId {
        Uuid::from_u128(value).into()
    }

    fn inline_property(world: &World, entity: Entity, name: &str) -> String {
        world
            .get::<InlineStyle>(entity)
            .expect("production inline style")
            .clone()
            .get(name)
            .expect("projected style property")
            .to_owned()
    }

    fn inline_font_size(world: &World, entity: Entity) -> f32 {
        inline_property(world, entity, "font-size")
            .strip_suffix("px")
            .expect("pixel size")
            .parse()
            .expect("numeric pixel size")
    }

    fn line(start_ms: u64, end_ms: Option<u64>, text: &str) -> LyricLine {
        LyricLine {
            start_ms,
            end_ms,
            text: text.to_string(),
            translation: None,
            ..Default::default()
        }
    }

    fn position(current_ms: u64, total_ms: u64) -> lianyin_share::structs::player_state::PlaybackPosition {
        lianyin_share::structs::player_state::PlaybackPosition {
            current_ms,
            total_ms,
            buffer_fill: 0.0,
        }
    }

    fn synced_lyrics(requested_music_id: MusicId, text: &str) -> MusicLyrics {
        MusicLyrics {
            requested_music_id: requested_music_id.clone(),
            resolved_music_id: requested_music_id,
            source_endpoint_id: None,
            source_auth_epoch: None,
            status: LyricsStatus::Synced,
            format: lianyin_share::structs::lyrics::LyricsFormat::Lrc,
            source: lianyin_share::structs::lyrics::LyricsSource::Embedded,
            content_hash: format!("hash-{text}"),
            parse_status: lianyin_share::structs::lyrics::LyricsParseStatus::Ok,
            lines: vec![line(1_000, Some(2_000), text)],
            plain_text: String::new(),
            updated_at_ms: 1,
        }
    }

    // T2/default: real lyrics sync/row observer -> generated Invoke boundary.
    // T0/T1 guard tests cannot catch a retained row failing to rebind on normal
    // sync when two queue entries share the same cached lyrics document.
    #[tokio::test]
    async fn synced_lyrics_row_seek_rejects_old_entry_then_rebinds_reused_document() {
        use crate::{
            invoke_sender::InvokeSender,
            ui::{
                playback_projection::current_zone::{
                    project_current_zone_playback, refresh_current_zone_projection_resource,
                },
                view::player::tests::{CapturedPlayerPageTasks, capture_player_page_task},
            },
        };
        use lianyin_share::structs::{
            invoke::{Ivk, PlaybackReceipt},
            player_state::{
                PlayerState, ZoneAuthoritySummary, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
                ZoneSyncState,
            },
            query::PlayCursor,
            zone_control::ZoneEntryIntent,
        };
        use std::time::Duration;
        use tokio::{sync::mpsc, time::timeout};

        fn sync(world: &mut World) {
            world
                .run_system_cached(sync_player_lyrics_page)
                .expect("lyrics fixture contains required sync resources");
            world.flush();
        }

        fn take_task(world: &mut World) -> AsyncTask {
            let mut tasks = world.resource_mut::<CapturedPlayerPageTasks>();
            assert_eq!(tasks.0.len(), 1, "one consumer action must dispatch one task");
            tasks.0.pop().unwrap()
        }

        async fn assert_seek(world: &mut World, entry: ZoneEntryIntent) {
            let mut task = take_task(world);
            let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
            let request = task.0.take().unwrap()(InvokeSender { ivk_tx });
            let receive = async {
                let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.expect("lyrics row seek Invoke") else {
                    panic!("lyrics seek must preserve playback input order");
                };
                let Ivk::SeekMusic(reply, params) = *request else {
                    panic!("activating a synced lyrics row must submit SeekMusic");
                };
                assert_eq!(params.guard.target, crate::zone_test_support::target("lyrics-zone"));
                assert_eq!(params.guard.control_authority_revision, 1);
                assert_eq!(params.entry, Some(entry));
                assert_eq!(params.position_ms, 3_217, "seek must use the clicked block start");
                reply
                    .send(Ok(PlaybackReceipt::Handled {
                        zone_id: "lyrics-zone".into(),
                    }))
                    .unwrap();
            };
            let (result, ()) = timeout(Duration::from_secs(2), async { tokio::join!(request, receive) })
                .await
                .expect("lyrics seek task must complete through the typed reply");
            result.unwrap().apply(world);
            assert!(ivk_rx.try_recv().is_err(), "one row activation must not duplicate Seek");
        }

        let music = music_id(19);
        let target = crate::zone_test_support::target("lyrics-zone");
        let entry_a = ZoneEntryIntent::Queue {
            queue_id: "lyrics-queue".into(),
            cursor: PlayCursor::ExplicitEntry {
                entry_id: Uuid::from_u128(101).into(),
            },
            input_id: 7,
        };
        let entry_b = ZoneEntryIntent::Queue {
            cursor: PlayCursor::ExplicitEntry {
                entry_id: Uuid::from_u128(102).into(),
            },
            input_id: 8,
            queue_id: "lyrics-queue".into(),
        };
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(target.host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active { target },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "lyrics-zone".into(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: true,
                is_available: true,
            }],
        });
        let mut playback = PlayerState {
            zone_id: "lyrics-zone".into(),
            control_authority_revision: Some(1),
            music_id: Some(music.clone()),
            music_list_id: Some("lyrics-queue".into()),
            play_cursor: Some(PlayCursor::ExplicitEntry {
                entry_id: Uuid::from_u128(101).into(),
            }),
            playback_input_id: Some(7),
            playback_position: Some(position(1_500, 10_000)),
            playback_state: Some(PlaybackState::Playing),
            ..Default::default()
        };
        assert!(cache.apply_player_state_change(&playback));
        let mut world = World::new();
        world.insert_resource(project_current_zone_playback(&cache));
        world.insert_resource(cache);
        world.insert_resource(crate::i18n::build_i18n("en"));
        world.init_resource::<PlayerLyricsState>();
        world.init_resource::<PlaybackDisplayClock>();
        world.init_resource::<Time>();
        world.init_resource::<Time<Real>>();
        world.init_resource::<CapturedPlayerPageTasks>();
        world.add_observer(capture_player_page_task);
        world.spawn(PlayerLyricsSection);
        world.spawn((PlayerLyricsContent, Node::default()));

        // Load through the real consumer, substituting only the backend reply.
        sync(&mut world);
        let mut load = take_task(&mut world);
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let request = load.0.take().unwrap()(InvokeSender { ivk_tx });
        let receive = async {
            let Ivk::GetMusicLyrics(reply, params) = ivk_rx.recv().await.expect("lyrics load Invoke") else {
                panic!("local playback must load lyrics in the local MusicId namespace");
            };
            assert_eq!(params.music_id, music);
            let mut lyrics = synced_lyrics(music, "seek target");
            lyrics.lines = vec![line(3_217, None, "seek target")];
            reply.send(Ok(lyrics)).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(2), async { tokio::join!(request, receive) })
            .await
            .expect("lyrics load task must complete through the typed reply");
        result.unwrap().apply(&mut world);
        sync(&mut world);
        let row = world
            .query_filtered::<Entity, With<PlayerLyricsLine>>()
            .single(&world)
            .expect("normal lyrics sync mounts the only synced block");
        world.trigger(TapActivate { entity: row });
        world.flush();
        assert_seek(&mut world, entry_a).await;

        // The entry changes before lyrics sync. The displayed row still belongs
        // to A and must not be silently redirected to B by a fresh click capture.
        playback.play_cursor = Some(PlayCursor::ExplicitEntry {
            entry_id: Uuid::from_u128(102).into(),
        });
        playback.playback_input_id = Some(8);
        assert!(
            world
                .resource_mut::<PlayerStateCache>()
                .apply_player_state_change(&playback)
        );
        refresh_current_zone_projection_resource(&mut world);
        world.trigger(TapActivate { entity: row });
        world.flush();
        assert!(
            world.resource::<CapturedPlayerPageTasks>().0.is_empty(),
            "the stale lyrics row must not submit a seek to the new entry before sync"
        );

        // Same music/source/authority: normal sync rebinds the retained document.
        sync(&mut world);
        assert_eq!(
            world
                .query_filtered::<Entity, With<PlayerLyricsLine>>()
                .single(&world)
                .unwrap(),
            row,
            "changing only the queue entry must reuse the lyrics document and row"
        );
        assert!(
            world.resource::<CapturedPlayerPageTasks>().0.is_empty(),
            "reusing the document must not acquire the same lyrics again"
        );
        world.trigger(TapActivate { entity: row });
        world.flush();
        assert_seek(&mut world, entry_b).await;
    }

    #[test]
    fn zone_shared_control_lyrics_cache_separates_host_entries_and_late_results() {
        let mut state = PlayerLyricsState::default();
        let id = music_id(42);
        let epochs = LyricsEpochSnapshot::from_map(&HashMap::new());
        let mut entry = lianyin_share::structs::zone_control::ZoneEntryRef {
            target: crate::zone_test_support::target("room"),
            queue_id: "queue".into(),
            entry_id: Uuid::from_u128(7).into(),
        };
        let first = LyricsSourceScope::Shared {
            entry: entry.clone(),
            host_runtime_epoch: Uuid::from_u128(1),
        };
        state.bind_source(first.clone());
        let request = state.begin_request(id.clone(), Some(1), epochs.clone());
        assert_eq!(
            state.apply_response(
                &request,
                synced_lyrics(id.clone(), "first host"),
                Some(&id),
                Some(1),
                &epochs
            ),
            LyricsLanding::Applied
        );
        let before = state.display_state.clone();
        state.invalidate_for_music(&id);
        assert_eq!(
            state.display_state, before,
            "a local-catalog event cannot change a host entry's lyrics"
        );
        entry.target.host_endpoint_id = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        state.bind_source(LyricsSourceScope::Shared {
            entry,
            host_runtime_epoch: Uuid::from_u128(1),
        });
        assert!(
            !state.apply_cached_if_available(&id, Some(1), &epochs),
            "another host's identical MusicId is a different display entry"
        );
        let second = state.begin_request(id.clone(), Some(1), epochs.clone());
        state.bind_source(first);
        assert_eq!(
            state.apply_response(
                &second,
                synced_lyrics(id.clone(), "late second host"),
                Some(&id),
                Some(1),
                &epochs
            ),
            LyricsLanding::Discarded
        );
        assert!(
            state.apply_cached_if_available(&id, Some(1), &epochs),
            "returning to the same entry may reuse its own lyrics"
        );
        let PlayerLyricsDisplayState::Ready { lyrics } = &state.display_state else {
            panic!("first entry lyrics should be restored");
        };
        assert_eq!(lyrics.lines[0].text, "first host");

        let stale = state.begin_request(id.clone(), Some(1), epochs.clone());
        state.content_revision.lyrics = 1;
        assert!(!state.request_is_current(&id, Some(1), &HashMap::new()));
        assert_eq!(
            state.apply_response(&stale, synced_lyrics(id.clone(), "stale"), Some(&id), Some(1), &epochs),
            LyricsLanding::Discarded
        );
        let refreshed = state.begin_request(id.clone(), Some(1), epochs.clone());
        assert!(
            matches!(&state.display_state, PlayerLyricsDisplayState::Ready { lyrics } if lyrics.lines[0].text == "first host")
        );
        assert_eq!(
            state.apply_response(
                &refreshed,
                synced_lyrics(id.clone(), "updated"),
                Some(&id),
                Some(1),
                &epochs
            ),
            LyricsLanding::Applied
        );
        // A new connected baseline in the same host process also refreshes lyrics.
        state.content_revision.observation = 2;
        assert!(!state.request_is_current(&id, Some(1), &HashMap::new()));
        let retry = state.begin_request(id.clone(), Some(1), epochs.clone());
        state.apply_response(
            &retry,
            MusicLyrics::unavailable(id.clone()),
            Some(&id),
            Some(1),
            &epochs,
        );
        assert!(
            matches!(&state.display_state, PlayerLyricsDisplayState::Ready { lyrics } if lyrics.lines[0].text == "updated")
        );
        state.force_retry();
        let cleared = state.begin_request(id.clone(), Some(1), epochs.clone());
        state.apply_response(
            &cleared,
            MusicLyrics::empty(id.clone(), id.clone()),
            Some(&id),
            Some(1),
            &epochs,
        );
        assert!(matches!(
            state.display_state,
            PlayerLyricsDisplayState::Status {
                status: LyricsStatus::Empty,
                ..
            }
        ));
    }

    // T1: real cache -> playback projection -> lyrics page, without renderer or IO.
    #[test]
    fn zone_shared_control_pending_entry_does_not_relabel_previous_lyrics() {
        use lianyin_share::structs::{
            emit::{ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
            player_state::{PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
            zone_control::{ZoneCapabilities, ZoneQueues, ZoneSharedSnapshot},
        };
        let target = crate::zone_test_support::target("shared");
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                    .parse()
                    .unwrap(),
            ),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active { target: target.clone() },
            summaries: Vec::new(),
        });
        cache.begin_shared_observation(&target, 1);
        cache.apply_shared_observation(&ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Snapshot(Box::new(ZoneSharedSnapshot {
                target: target.clone(),
                host_runtime_epoch: uuid::Uuid::from_u128(1),
                output_levels: Default::default(),
                output_device_names: Default::default(),
                snapshot_revision: 1,
                input_id: 1,
                playback_intent: PlaybackState::Buffering,
                name: "Shared".into(),
                player: PlayerState {
                    zone_id: target.zone_id.clone(),
                    music_id: Some(music_id(20)),
                    playback_state: Some(PlaybackState::Buffering),
                    ..Default::default()
                },
                sync: Default::default(),
                devices: Vec::new(),
                members: Vec::new(),
                overlay: None,
                caller_capabilities: ZoneCapabilities::ALL,
                queues: Vec::new(),
                workspace: ZoneQueues {
                    target,
                    revision: 0,
                    queues: Vec::new(),
                },
                queue_metadata: None,
                cleanup: Vec::new(),
            })),
        });
        let projection = crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache);
        assert_eq!(projection.snapshot().unwrap().music_id, Some(music_id(20)));
        let mut world = World::new();
        world.insert_resource(PlayerLyricsState {
            display_state: PlayerLyricsDisplayState::Ready {
                lyrics: synced_lyrics(music_id(19), "previous song"),
            },
            ..Default::default()
        });
        world.insert_resource(cache);
        world.insert_resource(projection);
        world.insert_resource(Time::<()>::default());
        world.init_resource::<Time<Real>>();
        world.spawn(PlayerLyricsSection);
        assert_eq!(LyricsSourceScope::from_world(&world), LyricsSourceScope::Unavailable);
        let mut schedule = Schedule::default();
        schedule.add_systems(sync_player_lyrics_page);
        schedule.run(&mut world);
        assert!(matches!(
            world.resource::<PlayerLyricsState>().display_state,
            PlayerLyricsDisplayState::Idle
        ));
    }

    fn computed_node(size: Vec2, content_size: Vec2) -> ComputedNode {
        let mut node = ComputedNode::default();
        node.size = size;
        node.content_size = content_size;
        node.unrounded_size = size;
        node.inverse_scale_factor = 1.0;
        node
    }

    fn scaled_computed_node(
        size: Vec2,
        content_size: Vec2,
        inverse_scale_factor: f32,
        layout_scroll_y: f32,
    ) -> ComputedNode {
        let mut node = computed_node(size, content_size);
        node.inverse_scale_factor = inverse_scale_factor;
        node.scroll_position.y = layout_scroll_y;
        node
    }

    fn ui_transform_y(y: f32) -> UiGlobalTransform {
        UiGlobalTransform::from(bevy::math::Affine2::from_translation(Vec2::new(0.0, y)))
    }

    struct VisualLyricsFixture {
        world: World,
        content: Entity,
        lines: Vec<Entity>,
        primary: Vec<Entity>,
        translations: Vec<Entity>,
    }

    fn mounted_lyrics_entity_ids(world: &World) -> (Vec<Entity>, Vec<Entity>, Vec<Entity>) {
        let state = world.resource::<PlayerLyricsState>();
        (
            state.ui_mount.lines.iter().map(|line| line.line).collect(),
            state
                .ui_mount
                .lines
                .iter()
                .flat_map(|line| line.primary.iter().copied())
                .collect(),
            state
                .ui_mount
                .lines
                .iter()
                .flat_map(|line| line.translations.iter().copied())
                .collect(),
        )
    }

    fn visual_lyrics_fixture(
        width: u32,
        height: u32,
        layout_snapshot: Option<LyricsLayoutMetrics>,
    ) -> VisualLyricsFixture {
        let music = music_id(19);
        let mut lyrics = synced_lyrics(music.clone(), "first");
        let mut first = line(1_000, None, "first");
        first.translation = Some("第一".to_string());
        let mut second = line(3_000, None, "second");
        second.translation = Some("第二".to_string());
        lyrics.lines = vec![first, second];
        for block_index in 2..5 {
            let mut extra = line(1_000 + block_index as u64 * 2_000, None, &format!("line-{block_index}"));
            extra.translation = Some(format!("translation-{block_index}"));
            lyrics.lines.push(extra);
        }
        let active_block = Some(ActiveLyricsBlock::Active(0));
        let display_state = PlayerLyricsDisplayState::Ready { lyrics };
        let metrics = lyrics_layout_metrics(width as f32, height as f32, 100);
        let mut state = PlayerLyricsState {
            display_state,
            current_signature: Some(LyricsRequestSignature {
                content_revision: Default::default(),
                source_scope: LyricsSourceScope::Local,
                music_id: music.clone(),
                control_authority_revision: None,
                epoch_snapshot: LyricsEpochSnapshot { values: Vec::new() },
            }),
            ..Default::default()
        };
        state
            .sync_ready_projection(Some(&position(1_500, 10_000)))
            .expect("fixture projection");
        state.layout = layout_snapshot.map(|metrics| LyricsLayoutProjection { metrics });

        let mut world = World::default();
        world.init_resource::<Time<Real>>();
        world.insert_resource(state);
        let mut window = Window::default();
        window.resolution = WindowResolution::new(width, height);
        world.spawn((window, PrimaryWindow));
        world.spawn(PlayerLyricsSection);
        let content = world.spawn((PlayerLyricsContent, Node::default())).id();

        let mut lines = Vec::new();
        let mut primary = Vec::new();
        let mut translations = Vec::new();
        for block_index in 0..5 {
            let tone = lyrics_line_tone(block_index, active_block);
            let mut lyric = line(block_index as u64 * 2_000, None, &format!("line-{block_index}"));
            lyric.translation = Some(format!("translation-{block_index}"));
            let mounted = spawn_synced_block(
                &mut world,
                content,
                block_index,
                &LyricsBlock {
                    start_ms: lyric.start_ms,
                    effective_end_ms: None,
                    lines: vec![lyric],
                },
                tone,
                metrics,
            );
            lines.push(mounted.line);
            primary.push(mounted.primary[0]);
            translations.push(mounted.translations[0]);
        }

        let revision = world
            .resource::<PlayerLyricsState>()
            .document
            .as_ref()
            .expect("fixture document")
            .revision;
        world.resource_mut::<PlayerLyricsState>().ui_mount = LyricsUiMount {
            content_entity: Some(content),
            applied_display: Some(LyricsAppliedDisplay::Document(revision)),
            lines: lines
                .iter()
                .zip(&primary)
                .zip(&translations)
                .enumerate()
                .map(|(block_index, ((&line, &primary), &translation))| LyricsLineEntities {
                    block_index,
                    line,
                    primary: vec![primary],
                    translations: vec![translation],
                })
                .collect(),
            pending_scroll: false,
            reset_scroll: false,
            translation: default(),
        };

        world.clear_trackers();
        VisualLyricsFixture {
            world,
            content,
            lines,
            primary,
            translations,
        }
    }

    fn assert_lyrics_components_unchanged(
        world: &World,
        content: Entity,
        lines: &[Entity],
        primary: &[Entity],
        translations: &[Entity],
    ) {
        assert!(
            !world
                .entity(content)
                .get_ref::<Node>()
                .expect("content node")
                .is_changed()
        );
        for ((&line, &primary), &translation) in lines.iter().zip(primary).zip(translations) {
            assert_lyrics_line_components_unchanged(world, line, primary, translation);
        }
    }

    fn assert_lyrics_line_components_unchanged(world: &World, line: Entity, primary: Entity, translation: Entity) {
        assert!(!world.entity(line).get_ref::<Node>().expect("line node").is_changed());
        assert!(
            !world
                .entity(line)
                .get_ref::<ClassList>()
                .expect("line font color")
                .is_changed()
        );
        for entity in [primary, translation] {
            assert!(
                !world
                    .entity(entity)
                    .get_ref::<InlineStyle>()
                    .expect("text font")
                    .is_changed()
            );
            assert!(
                !world
                    .entity(entity)
                    .get_ref::<LineHeight>()
                    .expect("line height")
                    .is_changed()
            );
            assert!(
                !world
                    .entity(entity)
                    .get_ref::<TextLayout>()
                    .expect("text layout")
                    .is_changed()
            );
            assert!(
                !world
                    .entity(entity)
                    .get_ref::<ClassList>()
                    .expect("text color")
                    .is_changed()
            );
        }
    }

    #[test]
    fn same_start_lines_form_one_block_in_stable_order() {
        let blocks = lyric_blocks(
            &[
                line(2_000, None, "second"),
                line(1_000, None, "first-a"),
                line(1_000, None, "first-b"),
            ],
            10_000,
        );

        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].start_ms, 1_000);
        assert_eq!(blocks[0].effective_end_ms, Some(2_000));
        assert_eq!(
            blocks[0]
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            vec!["first-a", "first-b"]
        );
    }

    #[test]
    fn active_block_uses_effective_highlight_window() {
        let lines = vec![line(1_000, None, "a"), line(3_000, None, "b")];

        assert_eq!(
            active_block_at(&lyric_blocks(&lines, 10_000), 1_500),
            Some(ActiveLyricsBlock::Active(0))
        );
        assert_eq!(
            active_block_at(&lyric_blocks(&lines, 10_000), 3_500),
            Some(ActiveLyricsBlock::Active(1))
        );
    }

    #[test]
    fn active_block_uses_display_clock_when_projection_position_lags() {
        let lines = vec![line(1_000, None, "a"), line(3_000, None, "b")];
        let selected_position =
            lyrics_active_position(Some(position(3_500, 10_000)), Some(position(1_500, 10_000)), false)
                .expect("display clock position should be selected");

        assert_eq!(
            active_block_at(
                &lyric_blocks(&lines, selected_position.total_ms),
                selected_position.current_ms,
            ),
            Some(ActiveLyricsBlock::Active(1))
        );
    }

    #[test]
    fn active_block_does_not_use_projection_fallback_when_display_clock_suppresses_fallback() {
        let selected_position = lyrics_active_position(None, Some(position(1_500, 10_000)), true);

        assert!(selected_position.is_none());
    }

    #[test]
    fn active_block_uses_projection_when_fallback_allowed_and_display_clock_missing() {
        let selected_position = lyrics_active_position(None, Some(position(1_500, 10_000)), false);

        assert_eq!(
            selected_position.as_ref().map(|position| position.current_ms),
            Some(1_500)
        );
        assert_eq!(
            selected_position.as_ref().map(|position| position.total_ms),
            Some(10_000)
        );
    }

    #[test]
    fn buffering_fallback_suppression_clears_lyrics_cursor_without_projection_rollback() {
        let music = music_id(18);
        let mut lyrics = synced_lyrics(music, "first");
        lyrics.lines = vec![line(1_000, None, "first"), line(3_000, None, "second")];
        let mut state = PlayerLyricsState {
            display_state: PlayerLyricsDisplayState::Ready { lyrics },
            current_signature: Some(LyricsRequestSignature {
                content_revision: Default::default(),
                source_scope: LyricsSourceScope::Local,
                music_id: music_id(18),
                control_authority_revision: None,
                epoch_snapshot: LyricsEpochSnapshot { values: Vec::new() },
            }),
            ..Default::default()
        };
        state
            .sync_ready_projection(Some(&position(3_500, 10_000)))
            .expect("fixture projection");

        let selected_position = lyrics_active_position(None, Some(position(1_500, 10_000)), true);
        let changed = state
            .sync_ready_projection(selected_position.as_ref())
            .unwrap()
            .1
            .is_some();

        assert!(changed);
        assert_eq!(state.cursor.and_then(|cursor| cursor.active_block), None);
    }

    #[test]
    fn explicit_end_before_next_start_enters_interlude() {
        let lines = vec![line(1_000, Some(2_000), "a"), line(5_000, None, "b")];

        assert_eq!(
            active_block_at(&lyric_blocks(&lines, 10_000), 2_500),
            Some(ActiveLyricsBlock::Interlude)
        );
    }

    #[test]
    fn final_line_without_end_continues_until_track_end() {
        let lines = vec![line(1_000, None, "a")];

        assert_eq!(
            active_block_at(&lyric_blocks(&lines, 10_000), 9_000),
            Some(ActiveLyricsBlock::Active(0))
        );
        assert_eq!(
            active_block_at(&lyric_blocks(&lines, 10_000), 10_000),
            Some(ActiveLyricsBlock::Interlude)
        );
    }

    #[test]
    fn progress_before_first_line_is_before_first_state() {
        let lines = vec![line(1_000, None, "a")];

        assert_eq!(
            active_block_at(&lyric_blocks(&lines, 10_000), 500),
            Some(ActiveLyricsBlock::BeforeFirst)
        );
    }

    #[test]
    fn cover_lyrics_previews_opening_lines_before_first_timestamp() {
        use super::super::{chrome, scene};
        use bevy::ecs::system::RunSystemOnce;

        let mut world = World::new();
        world.init_resource::<PlayerLyricsState>();
        world.init_resource::<scene::LiveCover>();
        world.insert_resource(crate::i18n::build_i18n("en"));
        let current = world.spawn((Text::default(), chrome::CurrentLyric)).id();
        let next = world.spawn((Text::default(), chrome::NextLyric)).id();
        let music = music_id(19);
        let epoch = LyricsEpochSnapshot { values: Vec::new() };
        let mut response = synced_lyrics(music.clone(), "first");
        response.lines = vec![line(30_000, Some(32_000), "first"), line(34_000, None, "second")];
        let mut state = world.resource_mut::<PlayerLyricsState>();
        let guard = state.begin_request(music.clone(), None, epoch.clone());
        assert_eq!(
            state.apply_response(&guard, response, Some(&music), None, &epoch),
            LyricsLanding::Applied
        );

        for (current_ms, expected) in [
            (0, ["first", "second"]),
            (30_000, ["first", "second"]),
            (33_000, ["", ""]),
            (34_000, ["second", ""]),
            (500, ["first", "second"]),
        ] {
            world
                .resource_mut::<PlayerLyricsState>()
                .sync_ready_projection(Some(&position(current_ms, 60_000)))
                .unwrap();
            world.run_system_once(chrome::sync_content).unwrap();
            assert_eq!(
                [current, next].map(|entity| world.get::<Text>(entity).unwrap().0.as_str()),
                expected
            );
        }
    }

    #[test]
    fn lyrics_line_tone_layers_active_near_soft_and_muted() {
        let active = Some(ActiveLyricsBlock::Active(3));

        assert_eq!(lyrics_line_tone(3, active), LyricsLineTone::Active);
        assert_eq!(lyrics_line_tone(2, active), LyricsLineTone::Near);
        assert_eq!(lyrics_line_tone(4, active), LyricsLineTone::Near);
        assert_eq!(lyrics_line_tone(1, active), LyricsLineTone::Soft);
        assert_eq!(lyrics_line_tone(5, active), LyricsLineTone::Soft);
        assert_eq!(lyrics_line_tone(0, active), LyricsLineTone::Muted);
        assert_eq!(lyrics_line_tone(6, active), LyricsLineTone::Muted);
    }

    #[test]
    fn lyrics_line_tone_mutes_when_no_active_line() {
        assert_eq!(
            lyrics_line_tone(0, Some(ActiveLyricsBlock::BeforeFirst)),
            LyricsLineTone::Muted
        );
        assert_eq!(
            lyrics_line_tone(0, Some(ActiveLyricsBlock::Interlude)),
            LyricsLineTone::Muted
        );
        assert_eq!(lyrics_line_tone(0, None), LyricsLineTone::Muted);
    }

    // T2: navigation feedback and the real document/row renderer; no request IO.
    #[test]
    fn pending_navigation_keeps_lyrics_only_for_the_same_zone() {
        use crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource;
        use lianyin_share::structs::player_state::{
            PlaybackSelectionPhase, PlaybackSelectionProjection, PlayerState, ZoneControlAuthoritySnapshot,
            ZoneControlAuthorityState,
        };
        let mut fixture = visual_lyrics_fixture(1200, 900, None);
        let world = &mut fixture.world;
        world.init_resource::<Time>();
        world.insert_resource(crate::i18n::build_i18n("en"));
        let target = crate::zone_test_support::target("zone-a");
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(target.host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active { target },
            summaries: vec![],
        });
        assert!(cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            control_authority_revision: Some(1),
            music_id: Some(music_id(19)),
            title: Some("first".into()),
            playback_state: Some(PlaybackState::Playing),
            ..default()
        }));
        let guard = cache.current_playback_guard().unwrap();
        world.insert_resource(cache);
        world.init_resource::<CurrentZonePlaybackProjection>();
        refresh_current_zone_projection_resource(world);
        let _task = crate::ui::playback_projection::selection_feedback::navigation_task(
            &mut world.commands(),
            guard,
            |_| async {
                Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                    zone_id: "zone-a".into(),
                })
            },
        );
        world.flush();
        let revision = world
            .resource::<PlayerLyricsState>()
            .document
            .as_ref()
            .unwrap()
            .revision;
        world.run_system_cached(sync_player_lyrics_page).unwrap();
        assert_eq!(
            world
                .resource::<PlayerLyricsState>()
                .document
                .as_ref()
                .map(|document| document.revision),
            Some(revision)
        );
        for line in fixture.lines {
            assert!(
                world.get::<PlayerLyricsLine>(line).is_some(),
                "pending navigation must retain lyric rows"
            );
        }
        let next_target = crate::zone_test_support::target("zone-b");
        let mut cache = world.resource_mut::<PlayerStateCache>();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(next_target.host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active { target: next_target },
            summaries: vec![],
        });
        assert!(cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-b".into(),
            control_authority_revision: Some(2),
            selection: Some(PlaybackSelectionProjection {
                request_id: 2,
                can_navigate: true,
                phase: PlaybackSelectionPhase::Preparing,
            }),
            playback_state: Some(PlaybackState::Buffering),
            ..default()
        }));
        refresh_current_zone_projection_resource(world);
        world.run_system_cached(sync_player_lyrics_page).unwrap();
        assert!(world.resource::<PlayerLyricsState>().document.is_none());
    }

    #[test]
    fn player_lyrics_visual_update_equivalent_second_frame_has_zero_component_changes() {
        let mut fixture = visual_lyrics_fixture(1200, 900, None);
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        fixture.world.clear_trackers();

        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert_lyrics_components_unchanged(
            &fixture.world,
            fixture.content,
            &fixture.lines,
            &fixture.primary,
            &fixture.translations,
        );
    }

    #[test]
    fn player_lyrics_visual_update_delayed_content_keeps_dirty_until_target_exists() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, None);
        fixture.world.insert_resource(crate::i18n::build_i18n("en"));
        fixture.world.resource_mut::<PlayerLyricsState>().ui_mount = LyricsUiMount::default();

        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        {
            let state = fixture.world.resource::<PlayerLyricsState>();
            assert_eq!(state.layout, Some(LyricsLayoutProjection { metrics }));
            assert!(state.ui_mount.applied_display.is_some());
        }
        assert_eq!(
            fixture.world.get::<Children>(fixture.content).map(Children::len),
            Some(5)
        );

        let old_content = fixture.content;
        fixture.world.clear_trackers();
        fixture.world.entity_mut(old_content).despawn();
        fixture.world.flush();
        let new_content = fixture.world.spawn((PlayerLyricsContent, Node::default())).id();
        fixture.world.init_resource::<super::super::PlayerPagePaneState>();
        let delta = fixture
            .world
            .resource_mut::<PlayerLyricsState>()
            .sync_ready_projection(Some(&position(3_500, 10_000)))
            .unwrap()
            .1;
        render_lyrics_if_needed(&mut fixture.world, delta, 0.0);
        fixture.world.flush();
        assert!(fixture.world.get::<Children>(new_content).is_none());
        assert!(matches!(
            fixture.world.resource::<PlayerLyricsState>().cover_preview(),
            CoverLyricsPreview::Lines(["second", _])
        ));
        fixture.world.resource_mut::<super::super::PlayerPagePaneState>().active = super::super::PlayerPagePane::Lyrics;
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();

        let state = fixture.world.resource::<PlayerLyricsState>();
        assert_eq!(state.layout, Some(LyricsLayoutProjection { metrics }));
        assert!(state.ui_mount.applied_display.is_some());
        assert_eq!(fixture.world.get::<Children>(new_content).map(Children::len), Some(5));
        let lines = fixture
            .world
            .resource::<PlayerLyricsState>()
            .ui_mount
            .lines
            .iter()
            .map(|line| line.line)
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 5);
        assert!(
            fixture
                .world
                .get::<ClassList>(lines[1])
                .unwrap()
                .contains("lyrics-active")
        );

        fixture.world.clear_trackers();
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert!(
            !fixture
                .world
                .entity(new_content)
                .get_ref::<Node>()
                .expect("stable new content node")
                .is_changed()
        );
        assert_eq!(fixture.world.get::<Children>(new_content).map(Children::len), Some(5));
        for line in lines {
            assert!(
                !fixture
                    .world
                    .entity(line)
                    .get_ref::<Node>()
                    .expect("stable line node")
                    .is_changed()
            );
            assert!(
                !fixture
                    .world
                    .entity(line)
                    .get_ref::<ClassList>()
                    .expect("stable line color")
                    .is_changed()
            );
        }
    }

    #[test]
    fn player_lyrics_covered_content_retains_rows_and_catches_up_on_reveal() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        let page_content = fixture
            .world
            .spawn((super::super::PlayerPageContent, Visibility::Hidden))
            .id();
        let original = mounted_lyrics_entity_ids(&fixture.world);
        let before = fixture.world.get::<ClassList>(fixture.lines[0]).unwrap().clone();
        let delta = fixture
            .world
            .resource_mut::<PlayerLyricsState>()
            .sync_ready_projection(Some(&position(3_500, 10_000)))
            .unwrap()
            .1;
        render_lyrics_if_needed(&mut fixture.world, delta, 1.0);
        fixture.world.flush();
        assert_eq!(fixture.world.get::<ClassList>(fixture.lines[0]), Some(&before));
        assert_eq!(mounted_lyrics_entity_ids(&fixture.world), original);

        fixture.world.entity_mut(page_content).insert(Visibility::Inherited);
        render_lyrics_if_needed(&mut fixture.world, None, 2.0);
        fixture.world.flush();
        assert!(
            !fixture
                .world
                .get::<ClassList>(fixture.lines[0])
                .unwrap()
                .contains("lyrics-active")
        );
        assert!(
            fixture
                .world
                .get::<ClassList>(fixture.lines[1])
                .unwrap()
                .contains("lyrics-active")
        );
        assert_eq!(mounted_lyrics_entity_ids(&fixture.world), original);
    }

    #[test]
    fn player_lyrics_visual_update_active_change_writes_only_different_values_then_stabilizes() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        fixture.world.clear_trackers();
        let cursor_delta = fixture
            .world
            .resource_mut::<PlayerLyricsState>()
            .sync_ready_projection(Some(&position(3_500, 10_000)))
            .unwrap()
            .1;
        assert!(cursor_delta.is_some());

        render_lyrics_if_needed(&mut fixture.world, cursor_delta, 0.0);
        fixture.world.flush();
        assert_lyrics_line_components_unchanged(
            &fixture.world,
            fixture.lines[4],
            fixture.primary[4],
            fixture.translations[4],
        );

        assert_eq!(
            inline_font_size(&fixture.world, fixture.primary[1]),
            metrics.primary_font_size
        );
        assert!(
            inline_property(&fixture.world, fixture.primary[1], "font-weight")
                .parse::<f32>()
                .unwrap()
                > inline_property(&fixture.world, fixture.primary[2], "font-weight")
                    .parse::<f32>()
                    .unwrap(),
            "the active line is emphasized over its neighbor"
        );
        assert_eq!(
            inline_font_size(&fixture.world, fixture.translations[1]),
            metrics.translation_font_size
        );
        assert!(
            inline_property(&fixture.world, fixture.translations[1], "font-weight")
                .parse::<f32>()
                .unwrap()
                > inline_property(&fixture.world, fixture.translations[2], "font-weight")
                    .parse::<f32>()
                    .unwrap(),
            "the active line is emphasized over its neighbor"
        );

        assert!(
            fixture
                .world
                .entity(fixture.lines[2])
                .get_ref::<ClassList>()
                .expect("soft-to-near line font color")
                .is_changed()
        );
        assert!(
            !fixture
                .world
                .entity(fixture.lines[2])
                .get_ref::<Node>()
                .expect("soft-to-near line node")
                .is_changed()
        );
        for entity in [fixture.primary[2], fixture.translations[2]] {
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<InlineStyle>()
                    .expect("equal active-change text font")
                    .is_changed()
            );
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<LineHeight>()
                    .expect("equal active-change line height")
                    .is_changed()
            );
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<TextLayout>()
                    .expect("equal active-change text layout")
                    .is_changed()
            );
            assert!(
                fixture
                    .world
                    .entity(entity)
                    .get_ref::<ClassList>()
                    .expect("soft-to-near text color")
                    .is_changed()
            );
        }

        fixture.world.clear_trackers();
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert_lyrics_components_unchanged(
            &fixture.world,
            fixture.content,
            &fixture.lines,
            &fixture.primary,
            &fixture.translations,
        );
    }

    #[test]
    fn player_lyrics_visual_update_preserves_font_family_and_other_inline_fields() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        let inherited_font = FontSource::Family("Inherited Test Family".into());
        for entity in fixture.primary.iter().chain(&fixture.translations) {
            assert!(
                fixture
                    .world
                    .get::<InlineStyle>(*entity)
                    .unwrap()
                    .clone()
                    .get("font-family")
                    .is_none(),
                "ordinary lyrics inherit their family from the player stylesheet"
            );
            fixture.world.get_mut::<TextFont>(*entity).unwrap().font = inherited_font.clone();
            let mut style = fixture
                .world
                .get_mut::<InlineStyle>(*entity)
                .expect("production inline style");
            style.set("font-family", "\"Inherited Test Family\"");
            style.set("letter-spacing", "0.25px");
        }
        fixture.world.clear_trackers();
        let delta = fixture
            .world
            .resource_mut::<PlayerLyricsState>()
            .sync_ready_projection(Some(&position(3_500, 10_000)))
            .unwrap()
            .1;
        render_lyrics_if_needed(&mut fixture.world, delta, 0.0);
        fixture.world.flush();
        for entity in fixture.primary.iter().chain(&fixture.translations) {
            assert_eq!(
                fixture.world.get::<TextFont>(*entity).unwrap().font,
                inherited_font.clone()
            );
            assert_eq!(
                inline_property(&fixture.world, *entity, "font-family"),
                "\"Inherited Test Family\""
            );
            assert_eq!(inline_property(&fixture.world, *entity, "letter-spacing"), "0.25px");
            assert!(
                !fixture
                    .world
                    .entity(*entity)
                    .get_ref::<TextFont>()
                    .unwrap()
                    .is_changed(),
                "projection must leave the inherited/rendered TextFont to Flair"
            );
        }
        assert!(
            inline_property(&fixture.world, fixture.primary[1], "font-weight")
                .parse::<f32>()
                .unwrap()
                > inline_property(&fixture.world, fixture.primary[2], "font-weight")
                    .parse::<f32>()
                    .unwrap(),
            "the active line is emphasized over its neighbor"
        );
    }

    #[test]
    fn player_lyrics_visual_update_layout_change_writes_once_then_stabilizes() {
        let mobile_metrics = lyrics_layout_metrics(600.0, 800.0, 100);
        let mut fixture = visual_lyrics_fixture(600, 800, Some(mobile_metrics));
        fixture.world.clear_trackers();
        let window_entity = {
            let mut query = fixture.world.query_filtered::<Entity, With<PrimaryWindow>>();
            query.single(&fixture.world).expect("primary window")
        };
        fixture
            .world
            .entity_mut(window_entity)
            .get_mut::<Window>()
            .unwrap()
            .resolution = WindowResolution::new(1200, 1000);
        let desktop_metrics = lyrics_layout_metrics(1200.0, 1000.0, 100);

        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();

        let line_node = fixture.world.get::<Node>(fixture.lines[0]).expect("line node");
        assert_eq!(line_node.min_height, Val::Px(desktop_metrics.line_min_height));
        assert_eq!(line_node.row_gap, Val::Px(desktop_metrics.line_gap));
        assert_eq!(
            inline_font_size(&fixture.world, fixture.primary[0]),
            desktop_metrics.primary_font_size
        );
        assert!(
            !fixture
                .world
                .entity(fixture.content)
                .get_ref::<Node>()
                .expect("content node")
                .is_changed()
        );
        assert!(
            fixture
                .world
                .entity(fixture.lines[0])
                .get_ref::<Node>()
                .expect("active line node")
                .is_changed()
        );
        assert!(
            fixture
                .world
                .entity(fixture.primary[0])
                .get_ref::<InlineStyle>()
                .expect("active primary font")
                .is_changed()
        );
        assert!(
            fixture
                .world
                .entity(fixture.translations[0])
                .get_ref::<InlineStyle>()
                .expect("active translation font")
                .is_changed()
        );
        assert!(
            fixture
                .world
                .entity(fixture.lines[1])
                .get_ref::<Node>()
                .expect("near line node")
                .is_changed()
        );
        assert!(
            !fixture
                .world
                .entity(fixture.lines[1])
                .get_ref::<ClassList>()
                .expect("near line font color")
                .is_changed()
        );
        assert!(
            fixture
                .world
                .entity(fixture.primary[1])
                .get_ref::<InlineStyle>()
                .expect("near primary font")
                .is_changed()
        );
        assert_eq!(
            inline_font_size(&fixture.world, fixture.primary[1]),
            desktop_metrics.primary_font_size
        );
        assert_eq!(
            fixture
                .world
                .entity(fixture.translations[1])
                .get_ref::<InlineStyle>()
                .expect("near translation font")
                .is_changed(),
            mobile_metrics.translation_font_size != desktop_metrics.translation_font_size,
            "translation style is written exactly when its projected size changes"
        );
        for entity in [fixture.primary[1], fixture.translations[1]] {
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<ClassList>()
                    .expect("near text color")
                    .is_changed()
            );
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<LineHeight>()
                    .expect("near line height")
                    .is_changed()
            );
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<TextLayout>()
                    .expect("near text layout")
                    .is_changed()
            );
        }
        assert!(
            !fixture
                .world
                .entity(fixture.lines[4])
                .get_ref::<ClassList>()
                .expect("muted line font color")
                .is_changed()
        );
        for entity in [fixture.primary[4], fixture.translations[4]] {
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<ClassList>()
                    .expect("muted text color")
                    .is_changed()
            );
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<LineHeight>()
                    .expect("muted line height")
                    .is_changed()
            );
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<TextLayout>()
                    .expect("muted text layout")
                    .is_changed()
            );
        }

        fixture.world.clear_trackers();
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert_lyrics_components_unchanged(
            &fixture.world,
            fixture.content,
            &fixture.lines,
            &fixture.primary,
            &fixture.translations,
        );
    }

    #[test]
    fn player_lyrics_visual_update_early_return_still_advances_follow_deadline() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        {
            let mut state = fixture.world.resource_mut::<PlayerLyricsState>();
            state.interaction.follow_enabled = false;
            state.interaction.follow_paused_until_seconds = Some(FOLLOW_PAUSE_SECONDS);
        }

        render_lyrics_if_needed(&mut fixture.world, None, FOLLOW_PAUSE_SECONDS);
        fixture.world.flush();

        let state = fixture.world.resource::<PlayerLyricsState>();
        assert!(state.interaction.follow_enabled);
        assert_eq!(state.interaction.follow_paused_until_seconds, None);
    }

    pub(super) fn timed_fixture() -> lianyin_media::lyrics::ParsedLyrics {
        use lianyin_media::lyrics::{LyricsCandidate, LyricsCandidateContent, parse_lyrics_candidate};
        parse_lyrics_candidate(LyricsCandidate {
            content: LyricsCandidateContent::Text(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../media/tests/fixtures/lyrics.ttml"
            ))),
            source: lianyin_share::structs::lyrics::LyricsSource::SidecarTtml,
            path_extension: Some("ttml"),
            embedded_hint: None,
        })
    }

    pub(in crate::ui::view::player) fn timed_lyrics_world() -> World {
        let mut world = visual_lyrics_fixture(390, 844, None).world;
        let parsed = timed_fixture();
        {
            let mut state = world.resource_mut::<PlayerLyricsState>();
            let PlayerLyricsDisplayState::Ready { lyrics } = &mut state.display_state else {
                unreachable!()
            };
            lyrics.content_hash = parsed.content_hash;
            lyrics.lines = parsed.lines;
            state.sync_ready_projection(Some(&position(8_000, 18_000))).unwrap();
        }
        world
    }

    #[test]
    fn player_lyrics_translations_keep_the_original_rows_and_manual_anchor() {
        use crate::ui::view::player::preferences::Preferences;
        use lianyin_share::structs::settings::LyricTranslation;

        let mut world = timed_lyrics_world();
        // An independent translation track can split a single original line.
        {
            let mut state = world.resource_mut::<PlayerLyricsState>();
            let PlayerLyricsDisplayState::Ready { lyrics } = &mut state.display_state else {
                unreachable!()
            };
            let variants = &mut lyrics.lines[3].variants;
            let english = variants.iter_mut().find(|v| v.language == "en").unwrap();
            english.text = "The breeze".into();
            english.start_ms = Some(6_000);
            let mut rest = english.clone();
            rest.text = "reaches my window".into();
            rest.start_ms = Some(8_000);
            variants.push(rest);
            lyrics.content_hash = "split-translation".into();
            state.sync_ready_projection(Some(&position(8_000, 18_000))).unwrap();
        }
        world.insert_resource(crate::i18n::build_i18n("zh-CN"));
        world.init_resource::<Preferences>();
        render_lyrics_if_needed(&mut world, None, 0.);
        world.flush();
        let rows = mounted_lyrics_entity_ids(&world);
        assert_eq!((rows.0.len(), rows.1.len(), rows.2.len()), (4, 5, 3));
        assert_eq!(world.get::<Text>(rows.2[0]).unwrap().0, "初见");
        let selected = rows.2[2];
        let slot = world.get::<ChildOf>(selected).unwrap().parent();
        assert_eq!(world.get::<Node>(slot).unwrap().display, Display::None);
        let viewport = world
            .spawn((
                PlayerLyricsViewport,
                computed_node(Vec2::splat(100.), Vec2::new(100., 500.)),
                ui_transform_y(50.),
                ScrollPosition(Vec2::new(0., 120.)),
            ))
            .id();
        let current = rows.0[2];
        world
            .entity_mut(current)
            .insert((computed_node(Vec2::splat(100.), Vec2::splat(100.)), ui_transform_y(40.)));
        world.resource_mut::<PlayerLyricsState>().pause_follow(0.);
        world.resource_mut::<Preferences>().value.lyric_translation = LyricTranslation::Language("EN".parse().unwrap());
        render_lyrics_if_needed(&mut world, None, 0.1);
        let both = "The breeze\nreaches my window";
        assert_eq!(world.get::<Text>(selected).unwrap().0, both);
        assert_eq!(world.get::<Node>(slot).unwrap().display, Display::Flex);
        world.entity_mut(current).insert(ui_transform_y(10.));
        render_lyrics_if_needed(&mut world, None, 0.2);
        world.flush();
        assert_eq!(world.get::<ScrollPosition>(viewport).unwrap().0.y, 90.);
        world.resource_mut::<Preferences>().value.lyric_translation = LyricTranslation::Off;
        render_lyrics_if_needed(&mut world, None, 0.3);
        assert_eq!(world.get::<Node>(slot).unwrap().display, Display::None);
        for (tag, expected) in [("jpn", "夕風が窓辺に届いた"), ("eng", both)] {
            world.resource_mut::<Preferences>().value.lyric_translation =
                LyricTranslation::Language(tag.parse().unwrap());
            render_lyrics_if_needed(&mut world, None, 0.4);
            assert_eq!(world.get::<Node>(slot).unwrap().display, Display::Flex);
            assert_eq!(world.get::<Text>(selected).unwrap().0, expected);
        }
        assert_eq!(mounted_lyrics_entity_ids(&world), rows);
    }

    #[test]
    fn player_lyrics_projection_same_block_frame_reuses_document_and_entities() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        let (revision, cursor, blocks_ptr) = {
            let state = fixture.world.resource::<PlayerLyricsState>();
            let document = state.document.as_ref().expect("fixture document");
            let LyricsDocumentBody::Synced(blocks) = &document.body else {
                panic!("fixture synced document");
            };
            (document.revision, state.cursor, blocks.as_ptr())
        };
        let line_entities = fixture.lines.clone();
        fixture.world.clear_trackers();

        let (document_changed, cursor_delta) = fixture
            .world
            .resource_mut::<PlayerLyricsState>()
            .sync_ready_projection(Some(&position(1_900, 10_000)))
            .expect("same-block projection");
        assert!(!document_changed);
        assert!(cursor_delta.is_none());
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();

        let state = fixture.world.resource::<PlayerLyricsState>();
        let document = state.document.as_ref().expect("stable document");
        let LyricsDocumentBody::Synced(blocks) = &document.body else {
            panic!("stable synced document");
        };
        assert_eq!(document.revision, revision);
        assert_eq!(state.cursor, cursor);
        assert_eq!(blocks.as_ptr(), blocks_ptr);
        assert_eq!(fixture.lines, line_entities);
        assert_lyrics_components_unchanged(
            &fixture.world,
            fixture.content,
            &fixture.lines,
            &fixture.primary,
            &fixture.translations,
        );
    }

    #[test]
    fn player_lyrics_projection_follow_pause_resume_preserves_line_entities() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        let original_mount_ids = mounted_lyrics_entity_ids(&fixture.world);
        let viewport = fixture.world.spawn(PlayerLyricsViewport).id();
        let button = fixture
            .world
            .spawn((
                PlayerLyricsFollowButton,
                Visibility::Hidden,
                bevy::ui::InteractionDisabled,
            ))
            .observe(on_player_lyrics_resume_follow_requested)
            .id();
        fixture
            .world
            .add_observer(move |event: On<ui_widget::StopScroll>, mut commands: Commands| {
                assert_eq!(event.entity, viewport);
                commands.entity(viewport).insert(Name::new("scroll stopped"));
            });

        fixture.world.resource_mut::<PlayerLyricsState>().pause_follow(1.0);
        render_lyrics_if_needed(&mut fixture.world, None, 1.0);
        fixture.world.flush();

        assert_eq!(mounted_lyrics_entity_ids(&fixture.world), original_mount_ids);
        assert_eq!(fixture.world.get::<Visibility>(button), Some(&Visibility::Inherited));
        assert!(fixture.world.get::<bevy::ui::InteractionDisabled>(button).is_none());

        render_lyrics_if_needed(&mut fixture.world, None, 7.0);
        fixture.world.flush();
        assert_eq!(mounted_lyrics_entity_ids(&fixture.world), original_mount_ids);
        assert_eq!(fixture.world.get::<Visibility>(button), Some(&Visibility::Hidden));
        assert!(fixture.world.get::<bevy::ui::InteractionDisabled>(button).is_some());

        fixture.world.resource_mut::<PlayerLyricsState>().pause_follow(8.0);
        render_lyrics_if_needed(&mut fixture.world, None, 8.0);
        fixture.world.flush();
        fixture.world.trigger(TapActivate { entity: button });
        fixture.world.flush();
        assert!(fixture.world.get::<Name>(viewport).is_some());
        assert!(fixture.world.resource::<PlayerLyricsState>().interaction.follow_enabled);
        render_lyrics_if_needed(&mut fixture.world, None, 8.1);
        fixture.world.flush();
        assert_eq!(mounted_lyrics_entity_ids(&fixture.world), original_mount_ids);
        assert_eq!(fixture.world.get::<Visibility>(button), Some(&Visibility::Hidden));
    }

    #[test]
    fn player_lyrics_projection_active_change_updates_only_affected_entities() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        fixture.world.clear_trackers();
        let delta = fixture
            .world
            .resource_mut::<PlayerLyricsState>()
            .sync_ready_projection(Some(&position(3_500, 10_000)))
            .expect("cursor projection")
            .1
            .expect("block transition");

        render_lyrics_if_needed(&mut fixture.world, Some(delta), 0.0);
        fixture.world.flush();

        assert_lyrics_line_components_unchanged(
            &fixture.world,
            fixture.lines[4],
            fixture.primary[4],
            fixture.translations[4],
        );
        assert!(
            fixture
                .world
                .entity(fixture.lines[2])
                .get_ref::<ClassList>()
                .expect("affected line color")
                .is_changed()
        );
        assert!(
            !fixture
                .world
                .entity(fixture.primary[2])
                .get_ref::<InlineStyle>()
                .expect("equal affected font")
                .is_changed()
        );
    }

    #[test]
    fn player_lyrics_projection_cursor_delta_ignores_invalid_non_affected_mapping() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        let invalid_non_affected = fixture.lines[4];
        fixture.world.entity_mut(invalid_non_affected).despawn();
        fixture.world.flush();
        let delta = fixture
            .world
            .resource_mut::<PlayerLyricsState>()
            .sync_ready_projection(Some(&position(3_500, 10_000)))
            .expect("cursor projection")
            .1
            .expect("block transition");

        render_lyrics_if_needed(&mut fixture.world, Some(delta), 0.0);
        fixture.world.flush();

        let state = fixture.world.resource::<PlayerLyricsState>();
        assert_eq!(state.ui_mount.content_entity, Some(fixture.content));
        assert_eq!(state.ui_mount.lines[4].line, invalid_non_affected);
        assert!(fixture.world.get_entity(state.ui_mount.lines[1].line).is_ok());
    }

    #[test]
    fn player_lyrics_projection_invalid_affected_mapping_clears_then_rebinds_mount() {
        for affected_kind in ["line", "primary", "translation"] {
            let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
            let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
            fixture.world.insert_resource(crate::i18n::build_i18n("en"));
            let invalid_affected = match affected_kind {
                "line" => fixture.lines[1],
                "primary" => fixture.primary[1],
                "translation" => fixture.translations[1],
                _ => unreachable!(),
            };
            fixture.world.entity_mut(invalid_affected).despawn();
            fixture.world.flush();
            let delta = fixture
                .world
                .resource_mut::<PlayerLyricsState>()
                .sync_ready_projection(Some(&position(3_500, 10_000)))
                .expect("cursor projection")
                .1
                .expect("block transition");

            render_lyrics_if_needed(&mut fixture.world, Some(delta), 0.0);
            fixture.world.flush();
            assert!(
                fixture
                    .world
                    .resource::<PlayerLyricsState>()
                    .ui_mount
                    .content_entity
                    .is_none(),
                "invalid affected {affected_kind} mapping must clear the mount"
            );

            render_lyrics_if_needed(&mut fixture.world, None, 0.0);
            fixture.world.flush();
            let state = fixture.world.resource::<PlayerLyricsState>();
            assert_eq!(state.ui_mount.content_entity, Some(fixture.content));
            assert_eq!(state.ui_mount.lines.len(), 5);
            let rebound = &state.ui_mount.lines[1];
            assert_ne!(rebound.line, invalid_affected);
            assert!(fixture.world.get_entity(rebound.line).is_ok());
            assert!(
                rebound
                    .primary
                    .iter()
                    .chain(&rebound.translations)
                    .all(|entity| *entity != invalid_affected && fixture.world.get_entity(*entity).is_ok()),
                "invalid affected {affected_kind} mapping must be rebound to live entities"
            );
        }
    }

    #[test]
    fn player_lyrics_projection_completed_scroll_stabilizes_equivalent_frame() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        let viewport = fixture
            .world
            .spawn((PlayerLyricsViewport, ScrollPosition(Vec2::new(0.0, 900.0))))
            .id();
        fixture
            .world
            .resource_mut::<PlayerLyricsState>()
            .ui_mount
            .pending_scroll = true;

        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert!(
            fixture.world.resource::<PlayerLyricsState>().ui_mount.pending_scroll,
            "centering remains pending until computed geometry is ready"
        );
        assert_eq!(fixture.world.get::<ScrollPosition>(viewport).unwrap().0.y, 0.0);

        fixture.world.entity_mut(viewport).insert((
            computed_node(Vec2::new(320.0, 200.0), Vec2::new(320.0, 760.0)),
            ui_transform_y(0.0),
        ));
        fixture.world.entity_mut(fixture.lines[0]).insert((
            computed_node(Vec2::new(320.0, LINE_HEIGHT_PX), Vec2::new(320.0, LINE_HEIGHT_PX)),
            ui_transform_y(318.0),
        ));
        let window = fixture
            .world
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(&fixture.world)
            .unwrap();
        fixture.world.get_mut::<Window>(window).unwrap().resolution = WindowResolution::new(1600, 1000);
        fixture.world.clear_trackers();
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert!(
            fixture.world.resource::<PlayerLyricsState>().ui_mount.pending_scroll,
            "layout changes must not consume stale positive computed geometry"
        );
        // Simulate the following layout pass moving the active line.
        fixture.world.entity_mut(fixture.lines[0]).insert(ui_transform_y(420.0));
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert!(!fixture.world.resource::<PlayerLyricsState>().ui_mount.pending_scroll);
        assert_eq!(fixture.world.get::<ScrollPosition>(viewport).unwrap().0.y, 420.0);
        assert!(
            fixture
                .world
                .entity(viewport)
                .get_ref::<ScrollPosition>()
                .expect("corrected scroll")
                .is_changed()
        );

        fixture.world.clear_trackers();
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert!(!fixture.world.resource::<PlayerLyricsState>().ui_mount.pending_scroll);
        assert!(
            !fixture
                .world
                .entity(viewport)
                .get_ref::<ScrollPosition>()
                .expect("stable scroll")
                .is_changed()
        );
    }

    #[test]
    fn replacing_lyrics_during_the_intro_drops_the_previous_songs_offset() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        fixture.world.insert_resource(crate::i18n::build_i18n("en"));
        let viewport = fixture
            .world
            .spawn((PlayerLyricsViewport, ScrollPosition(Vec2::new(0.0, 1200.0))))
            .id();
        let music = music_id(20);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut lyrics = synced_lyrics(music.clone(), "intro");
        lyrics.lines = vec![line(8_000, None, "opening line")];
        let mut state = fixture.world.resource_mut::<PlayerLyricsState>();
        let guard = state.begin_request(music.clone(), None, epochs.clone());
        assert_eq!(
            state.apply_response(&guard, lyrics, Some(&music), None, &epochs),
            LyricsLanding::Applied,
        );
        let (_, delta) = state.sync_ready_projection(Some(&position(2_000, 60_000))).unwrap();
        assert_eq!(state.cursor.unwrap().active_block, Some(ActiveLyricsBlock::BeforeFirst));

        render_lyrics_if_needed(&mut fixture.world, delta, 0.0);
        fixture.world.flush();
        assert_eq!(fixture.world.get::<ScrollPosition>(viewport).unwrap().0.y, 0.0);
    }

    #[test]
    fn player_lyrics_resize_uses_page_viewport_preserving_line_entities() {
        // Only ECS geometry changes; no native window or Winit is created.
        let mut fixture = visual_lyrics_fixture(1280, 720, None);
        let viewport = fixture
            .world
            .spawn((
                PlayerLyricsViewport,
                computed_node(Vec2::splat(480.0), Vec2::splat(480.0)),
            ))
            .id();
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        let text_entities = [fixture.primary[0], fixture.primary[1], fixture.translations[0]];
        let original: Vec<_> = text_entities
            .iter()
            .map(|entity| {
                let size = inline_font_size(&fixture.world, *entity);
                size
            })
            .collect();
        fixture
            .world
            .entity_mut(viewport)
            .insert(computed_node(Vec2::splat(240.0), Vec2::splat(240.0)));
        fixture.world.clear_trackers();
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        for (&entity, &before) in text_entities.iter().zip(&original) {
            assert_eq!(
                inline_font_size(&fixture.world, entity),
                before,
                "pane geometry must not select typography"
            );
            assert!(
                !fixture
                    .world
                    .entity(entity)
                    .get_ref::<InlineStyle>()
                    .unwrap()
                    .is_changed()
            );
        }
        let window = fixture
            .world
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(&fixture.world)
            .unwrap();
        fixture.world.get_mut::<Window>(window).unwrap().resolution = WindowResolution::new(1600, 900);
        fixture
            .world
            .entity_mut(viewport)
            .insert(computed_node(Vec2::splat(600.0), Vec2::splat(600.0)));
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        for (entity, before) in text_entities.into_iter().zip(original) {
            let after = inline_font_size(&fixture.world, entity);
            assert!(
                after > before,
                "active, ordinary and translated lyrics must all grow with the player"
            );
        }
        assert_eq!(
            fixture.world.get::<Node>(fixture.lines[0]).unwrap().min_height,
            Val::Px(lyrics_layout_metrics(1600.0, 900.0, 100).line_min_height)
        );
        fixture.world.clear_trackers();
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert_lyrics_components_unchanged(
            &fixture.world,
            fixture.content,
            &fixture.lines,
            &fixture.primary,
            &fixture.translations,
        );
    }

    #[test]
    fn plain_lyrics_resize_updates_font_without_replacing_text() {
        let mut fixture = visual_lyrics_fixture(1280, 720, None);
        fixture.world.insert_resource(crate::i18n::build_i18n("en"));
        let viewport = fixture
            .world
            .spawn((
                PlayerLyricsViewport,
                computed_node(Vec2::splat(480.0), Vec2::splat(480.0)),
            ))
            .id();
        {
            let mut state = fixture.world.resource_mut::<PlayerLyricsState>();
            let PlayerLyricsDisplayState::Ready { lyrics } = &mut state.display_state else {
                panic!("ready fixture")
            };
            lyrics.status = LyricsStatus::Plain;
            lyrics.plain_text = "Plain lyrics".into();
            lyrics.lines.clear();
            state.sync_ready_projection(Some(&position(1_500, 10_000))).unwrap();
        }
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        let text = fixture
            .world
            .query_filtered::<Entity, With<PlayerLyricsPlainText>>()
            .single(&fixture.world)
            .unwrap();
        let before = inline_font_size(&fixture.world, text);
        let window = fixture
            .world
            .query_filtered::<Entity, With<PrimaryWindow>>()
            .single(&fixture.world)
            .unwrap();
        fixture.world.get_mut::<Window>(window).unwrap().resolution = WindowResolution::new(1600, 900);
        fixture
            .world
            .entity_mut(viewport)
            .insert(computed_node(Vec2::splat(600.0), Vec2::splat(600.0)));
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        let after = inline_font_size(&fixture.world, text);
        assert!(after > before);
        assert_eq!(fixture.world.get::<Text>(text).unwrap().0, "Plain lyrics");
    }

    #[test]
    fn active_line_change_waits_for_updated_text_geometry_before_centering() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        let viewport = fixture
            .world
            .spawn((
                PlayerLyricsViewport,
                ScrollPosition(Vec2::ZERO),
                computed_node(Vec2::new(1200.0, 900.0), Vec2::new(1200.0, 2000.0)),
                ui_transform_y(0.0),
            ))
            .id();
        fixture.world.entity_mut(fixture.lines[1]).insert((
            computed_node(Vec2::new(1200.0, 76.0), Vec2::new(1200.0, 76.0)),
            ui_transform_y(300.0),
        ));
        let (_, delta) = fixture
            .world
            .resource_mut::<PlayerLyricsState>()
            .sync_ready_projection(Some(&position(3_500, 10_000)))
            .unwrap();
        assert!(delta.is_some());
        render_lyrics_if_needed(&mut fixture.world, delta, 0.0);
        fixture.world.flush();
        assert!(fixture.world.resource::<PlayerLyricsState>().ui_mount.pending_scroll);
        assert_eq!(fixture.world.get::<ScrollPosition>(viewport).unwrap().0.y, 0.0);
        fixture.world.entity_mut(fixture.lines[1]).insert(ui_transform_y(500.0));
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert!(!fixture.world.resource::<PlayerLyricsState>().ui_mount.pending_scroll);
        assert_eq!(fixture.world.get::<ScrollPosition>(viewport).unwrap().0.y, 500.0);
    }

    #[test]
    fn player_lyrics_projection_layout_change_preserves_entities_and_stabilizes() {
        let mobile = lyrics_layout_metrics(600.0, 800.0, 100);
        let mut fixture = visual_lyrics_fixture(600, 800, Some(mobile));
        let line_entities = fixture.lines.clone();
        let window = {
            let mut query = fixture.world.query_filtered::<Entity, With<PrimaryWindow>>();
            query.single(&fixture.world).expect("primary window")
        };
        fixture
            .world
            .entity_mut(window)
            .get_mut::<Window>()
            .expect("window")
            .resolution = WindowResolution::new(1200, 1000);
        fixture.world.clear_trackers();

        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert_eq!(fixture.lines, line_entities);
        assert!(
            fixture
                .world
                .entity(fixture.lines[0])
                .get_ref::<Node>()
                .expect("updated line")
                .is_changed()
        );

        fixture.world.clear_trackers();
        render_lyrics_if_needed(&mut fixture.world, None, 0.0);
        fixture.world.flush();
        assert_eq!(fixture.lines, line_entities);
        assert_lyrics_components_unchanged(
            &fixture.world,
            fixture.content,
            &fixture.lines,
            &fixture.primary,
            &fixture.translations,
        );
    }

    #[test]
    fn player_lyrics_projection_unmount_remount_rebinds_entities_without_rebuilding_document() {
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        fixture.world.insert_resource(crate::i18n::build_i18n("en"));
        {
            let mut state = fixture.world.resource_mut::<PlayerLyricsState>();
            state.pause_follow(10.0);
            state.mark_programmatic_scroll(88.0);
        }
        let (revision, blocks_ptr, deadline) = {
            let state = fixture.world.resource::<PlayerLyricsState>();
            let document = state.document.as_ref().expect("document");
            let LyricsDocumentBody::Synced(blocks) = &document.body else {
                panic!("synced document");
            };
            (
                document.revision,
                blocks.as_ptr(),
                state.interaction.follow_paused_until_seconds,
            )
        };
        fixture.world.entity_mut(fixture.content).despawn();
        let section = {
            let mut query = fixture.world.query_filtered::<Entity, With<PlayerLyricsSection>>();
            query.single(&fixture.world).expect("section")
        };
        fixture.world.entity_mut(section).despawn();
        fixture.world.flush();

        let mut schedule = Schedule::default();
        schedule.add_systems(sync_player_lyrics_page);
        schedule.run(&mut fixture.world);
        let state = fixture.world.resource::<PlayerLyricsState>();
        assert_eq!(state.document.as_ref().unwrap().revision, revision);
        assert_eq!(state.interaction.follow_paused_until_seconds, deadline);
        assert_eq!(state.interaction.programmatic_scroll_y, None);
        assert!(state.ui_mount.content_entity.is_none());
        assert!(state.layout.is_none());

        fixture.world.spawn(PlayerLyricsSection);
        let new_content = fixture.world.spawn((PlayerLyricsContent, Node::default())).id();
        render_lyrics_if_needed(&mut fixture.world, None, 10.5);
        fixture.world.flush();
        let state = fixture.world.resource::<PlayerLyricsState>();
        let LyricsDocumentBody::Synced(blocks) = &state.document.as_ref().unwrap().body else {
            panic!("synced document");
        };
        assert_eq!(blocks.as_ptr(), blocks_ptr);
        assert_eq!(state.ui_mount.content_entity, Some(new_content));
        assert_eq!(state.ui_mount.lines.len(), 5);
        assert!(
            state
                .ui_mount
                .lines
                .iter()
                .all(|line| !fixture.lines.contains(&line.line))
        );
    }

    #[test]
    fn player_lyrics_projection_response_change_discards_old_follow_deadline() {
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let second = music_id(41);
        let metrics = lyrics_layout_metrics(1200.0, 900.0, 100);
        let mut fixture = visual_lyrics_fixture(1200, 900, Some(metrics));
        fixture.world.insert_resource(crate::i18n::build_i18n("en"));
        let original_mount_ids = mounted_lyrics_entity_ids(&fixture.world);
        {
            let mut state = fixture.world.resource_mut::<PlayerLyricsState>();
            state.pause_follow(10.0);
            state.mark_programmatic_scroll(120.0);
            let second_guard = state.begin_request(second.clone(), Some(2), epochs.clone());
            state.apply_response(
                &second_guard,
                synced_lyrics(second.clone(), "second"),
                Some(&second),
                Some(2),
                &epochs,
            );
            let _ = state
                .sync_ready_projection(Some(&position(1_500, 10_000)))
                .expect("second projection");
        }

        render_lyrics_if_needed(&mut fixture.world, None, 10.0);
        fixture.world.flush();
        let (new_mount_ids, new_primary) = {
            let state = fixture.world.resource::<PlayerLyricsState>();
            assert!(state.interaction.follow_enabled);
            assert_eq!(state.interaction.follow_paused_until_seconds, None);
            assert_eq!(state.interaction.programmatic_scroll_y, None);
            assert_eq!(state.document.as_ref().unwrap().requested_music_id, second);
            (
                mounted_lyrics_entity_ids(&fixture.world),
                state.ui_mount.lines[0].primary[0],
            )
        };
        assert_ne!(new_mount_ids, original_mount_ids);
        assert_eq!(
            fixture
                .world
                .get::<Text>(new_primary)
                .expect("second response primary text")
                .0,
            "second"
        );

        render_lyrics_if_needed(&mut fixture.world, None, 13.0);
        fixture.world.flush();
        let state = fixture.world.resource::<PlayerLyricsState>();
        assert!(state.interaction.follow_enabled);
        assert_eq!(mounted_lyrics_entity_ids(&fixture.world), new_mount_ids);
    }

    #[test]
    fn player_lyrics_projection_duration_revision_preserves_follow_deadline() {
        let music = music_id(42);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        state.apply_response(
            &guard,
            synced_lyrics(music.clone(), "duration"),
            Some(&music),
            Some(1),
            &epochs,
        );
        state.sync_ready_projection(None).expect("zero-duration projection");
        let first_revision = state.document.as_ref().unwrap().revision;
        state.pause_follow(10.0);
        state.mark_programmatic_scroll(64.0);
        let deadline = state.interaction.follow_paused_until_seconds;

        let (document_changed, _) = state
            .sync_ready_projection(Some(&position(1_500, 10_000)))
            .expect("duration revision");

        assert!(document_changed);
        assert_ne!(state.document.as_ref().unwrap().revision, first_revision);
        assert!(!state.interaction.follow_enabled);
        assert_eq!(state.interaction.follow_paused_until_seconds, deadline);
        assert_eq!(state.interaction.programmatic_scroll_y, None);
    }

    #[test]
    fn player_lyrics_projection_revision_exhaustion_preserves_document_and_cursor() {
        let music = music_id(30);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        assert_eq!(
            state.apply_response(
                &guard,
                synced_lyrics(music.clone(), "first"),
                Some(&music),
                Some(1),
                &epochs,
            ),
            LyricsLanding::Applied
        );
        state
            .sync_ready_projection(Some(&position(1_500, 10_000)))
            .expect("initial projection");
        let document_before = state.document.clone();
        let cursor_before = state.cursor;
        state.next_document_revision = u64::MAX;
        let PlayerLyricsDisplayState::Ready { lyrics } = &mut state.display_state else {
            panic!("applied lyrics should be ready");
        };
        lyrics.content_hash = "changed".to_string();

        assert_eq!(
            state.sync_ready_projection(Some(&position(5_500, 10_000))),
            Err("lyrics document revision exhausted")
        );
        assert_eq!(state.document, document_before);
        assert_eq!(state.cursor, cursor_before);
        assert_eq!(state.next_document_revision, u64::MAX);
    }

    #[test]
    fn player_lyrics_projection_stale_response_cannot_replace_document() {
        let first = music_id(31);
        let second = music_id(32);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let old_guard = state.begin_request(first.clone(), Some(1), epochs.clone());
        let new_guard = state.begin_request(second.clone(), Some(2), epochs.clone());
        assert_eq!(
            state.apply_response(
                &new_guard,
                synced_lyrics(second.clone(), "new"),
                Some(&second),
                Some(2),
                &epochs,
            ),
            LyricsLanding::Applied
        );
        state
            .sync_ready_projection(Some(&position(1_500, 10_000)))
            .expect("current document");
        let revision = state.document.as_ref().expect("current document").revision;
        let mut world = World::default();
        world.insert_resource(state);

        let landing = world.resource_mut::<PlayerLyricsState>().apply_response(
            &old_guard,
            synced_lyrics(first, "old"),
            Some(&second),
            Some(2),
            &epochs,
        );

        let state = world.resource::<PlayerLyricsState>();
        assert_eq!(landing, LyricsLanding::Discarded);
        assert_eq!(state.document.as_ref().expect("unchanged document").revision, revision);
        assert_eq!(state.document.as_ref().unwrap().requested_music_id, second);
    }

    #[test]
    fn leaving_player_page_preserves_ready_lyrics_for_remount() {
        let music = music_id(15);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        assert_eq!(
            state.apply_response(
                &guard,
                synced_lyrics(music.clone(), "line"),
                Some(&music),
                Some(1),
                &epochs
            ),
            LyricsLanding::Applied
        );
        state
            .sync_ready_projection(Some(&position(1_500, 10_000)))
            .expect("ready projection");
        state.interaction.follow_enabled = false;
        state.interaction.follow_paused_until_seconds = Some(42.0);
        state.layout = Some(LyricsLayoutProjection {
            metrics: lyrics_layout_metrics(1200.0, 900.0, 100),
        });
        state.ui_mount.content_entity = Some(Entity::from_bits(42));
        state.mark_programmatic_scroll(128.0);

        let mut world = World::default();
        world.insert_resource(state);

        let mut schedule = Schedule::default();
        schedule.add_systems(sync_player_lyrics_page);
        schedule.run(&mut world);

        let state = world.resource::<PlayerLyricsState>();
        assert!(matches!(state.display_state, PlayerLyricsDisplayState::Ready { .. }));
        assert!(state.request_is_current(&music, Some(1), &HashMap::new()));
        assert_eq!(
            state.cursor.and_then(|cursor| cursor.active_block),
            Some(ActiveLyricsBlock::Active(0))
        );
        assert!(!state.interaction.follow_enabled);
        assert_eq!(state.interaction.follow_paused_until_seconds, Some(42.0));
        assert_eq!(state.ui_mount.content_entity, None);
        assert_eq!(state.layout, None);
        assert_eq!(state.interaction.programmatic_scroll_y, None);
    }

    #[test]
    fn stale_generation_response_does_not_replace_new_track() {
        let first = music_id(1);
        let second = music_id(2);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let old_guard = state.begin_request(first.clone(), Some(1), epochs.clone());
        let _new_guard = state.begin_request(second.clone(), Some(1), epochs.clone());

        let result = state.apply_response(&old_guard, synced_lyrics(first, "old"), Some(&second), Some(1), &epochs);

        assert_eq!(result, LyricsLanding::Discarded);
        assert!(matches!(
            state.display_state,
            PlayerLyricsDisplayState::Loading { ref music_id } if music_id == &second
        ));
    }

    #[test]
    fn incompatible_authority_revision_clears_remote_display() {
        let music = music_id(3);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(3), epochs.clone());

        let result = state.apply_response(
            &guard,
            synced_lyrics(music.clone(), "line"),
            Some(&music),
            Some(4),
            &epochs,
        );

        assert_eq!(result, LyricsLanding::ClearedRemote);
        assert!(matches!(state.display_state, PlayerLyricsDisplayState::Idle));
    }

    #[test]
    fn lyrics_epoch_notification_preserves_unaffected_documents() {
        for (endpoint, epoch, retained) in [
            (None, 2, true),
            (Some("other"), 2, true),
            (Some("peer"), 1, true),
            (Some("peer"), 2, false),
        ] {
            let music = music_id(4);
            let mut state = PlayerLyricsState::default();
            let epochs = LyricsEpochSnapshot {
                values: vec![("peer".into(), 1)],
            };
            let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
            let mut lyrics = synced_lyrics(music.clone(), "line");
            lyrics.source_endpoint_id = endpoint.map(str::to_owned);
            lyrics.source_auth_epoch = endpoint.map(|_| 1);
            let mut epochs = epochs;
            if endpoint == Some("other") {
                epochs.values.push(("other".into(), 1));
            }
            assert_eq!(
                state.apply_response(&guard, lyrics, Some(&music), Some(1), &epochs),
                LyricsLanding::Applied
            );
            state.sync_ready_projection(Some(&position(0, 10_000))).unwrap();
            let mut world = World::new();
            world.insert_resource(state);
            world.add_observer(on_lyrics_auth_epoch_changed_for_player_page);
            world.trigger(LyricsAuthEpochChanged(
                lianyin_share::structs::emit::LyricsAuthEpochChangedMsg {
                    endpoint_id: "peer".into(),
                    epoch,
                },
            ));
            assert_eq!(
                world.resource::<PlayerLyricsState>().document.is_some(),
                retained,
                "source {endpoint:?}, epoch {epoch}"
            );
        }
    }

    #[test]
    fn epoch_change_fails_closed_and_clears_remote_cache() {
        let music = music_id(4);
        let mut state = PlayerLyricsState::default();
        let old_epochs = LyricsEpochSnapshot {
            values: vec![("peer-a".to_string(), 1)],
        };
        let new_epochs = LyricsEpochSnapshot {
            values: vec![("peer-a".to_string(), 2)],
        };
        let guard = state.begin_request(music.clone(), Some(1), old_epochs.clone());
        let lyrics = synced_lyrics(music.clone(), "line");
        state.push_cache(&guard, &lyrics);

        let result = state.apply_response(&guard, lyrics, Some(&music), Some(1), &new_epochs);

        assert_eq!(result, LyricsLanding::ClearedRemote);
        assert!(state.cache.is_empty());
        assert!(matches!(state.display_state, PlayerLyricsDisplayState::Idle));
    }

    #[test]
    fn progress_change_alone_does_not_request_again_but_metadata_invalidation_does() {
        let music = music_id(5);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();

        assert!(!state.request_is_current(&music, Some(1), &HashMap::new()));
        let _guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        assert!(state.request_is_current(&music, Some(1), &HashMap::new()));

        state.invalidate_for_music(&music);
        assert!(!state.request_is_current(&music, Some(1), &HashMap::new()));
    }

    #[test]
    fn matching_signature_without_display_state_does_not_count_as_handled() {
        let music = music_id(16);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let _guard = state.begin_request(music.clone(), Some(1), epochs.clone());

        assert!(state.request_is_current(&music, Some(1), &HashMap::new()));

        state.display_state = PlayerLyricsDisplayState::Idle;
        state.in_flight = None;

        assert!(state.current_signature.is_some());
        assert!(!state.request_is_current(&music, Some(1), &HashMap::new()));
    }

    #[test]
    fn authority_revision_change_does_not_reuse_cached_lyrics() {
        let music = music_id(6);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        state.push_cache(&guard, &synced_lyrics(music.clone(), "line"));

        assert!(state.apply_cached_if_available(&music, Some(1), &epochs));
        assert!(!state.apply_cached_if_available(&music, Some(2), &epochs));
        assert!(!state.request_is_current(&music, Some(2), &HashMap::new()));
    }

    #[test]
    fn complete_epoch_snapshot_change_does_not_reuse_cache_with_same_max_epoch() {
        let music = music_id(7);
        let old_epochs = LyricsEpochSnapshot {
            values: vec![("peer-a".to_string(), 1), ("peer-b".to_string(), 3)],
        };
        let new_epochs_same_max = LyricsEpochSnapshot {
            values: vec![("peer-a".to_string(), 2), ("peer-b".to_string(), 3)],
        };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), old_epochs.clone());
        state.push_cache(&guard, &synced_lyrics(music.clone(), "line"));

        assert!(state.apply_cached_if_available(&music, Some(1), &old_epochs));
        assert!(!state.apply_cached_if_available(&music, Some(1), &new_epochs_same_max));
        assert!(!state.request_is_current(&music, Some(1), &HashMap::from_iter(new_epochs_same_max.values)));
    }

    #[test]
    fn remote_source_missing_epoch_fails_closed() {
        let music = music_id(8);
        let epochs = LyricsEpochSnapshot {
            values: vec![("peer-a".to_string(), 1)],
        };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        let mut lyrics = synced_lyrics(music.clone(), "line");
        lyrics.source_endpoint_id = Some("peer-a".to_string());

        let result = state.apply_response(&guard, lyrics, Some(&music), Some(1), &epochs);

        assert_eq!(result, LyricsLanding::ClearedRemote);
        assert!(matches!(state.display_state, PlayerLyricsDisplayState::Idle));
    }

    #[test]
    fn remote_source_epoch_mismatch_fails_closed() {
        let music = music_id(9);
        let epochs = LyricsEpochSnapshot {
            values: vec![("peer-a".to_string(), 1)],
        };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        let mut lyrics = synced_lyrics(music.clone(), "line");
        lyrics.source_endpoint_id = Some("peer-a".to_string());
        lyrics.source_auth_epoch = Some(2);

        let result = state.apply_response(&guard, lyrics, Some(&music), Some(1), &epochs);

        assert_eq!(result, LyricsLanding::ClearedRemote);
        assert!(matches!(state.display_state, PlayerLyricsDisplayState::Idle));
    }

    #[test]
    fn remote_source_epoch_match_lands() {
        let music = music_id(10);
        let epochs = LyricsEpochSnapshot {
            values: vec![("peer-a".to_string(), 1)],
        };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        let mut lyrics = synced_lyrics(music.clone(), "line");
        lyrics.source_endpoint_id = Some("peer-a".to_string());
        lyrics.source_auth_epoch = Some(1);

        let result = state.apply_response(&guard, lyrics, Some(&music), Some(1), &epochs);

        assert_eq!(result, LyricsLanding::Applied);
        assert!(matches!(state.display_state, PlayerLyricsDisplayState::Ready { .. }));
    }

    #[test]
    fn remote_source_initial_epoch_bootstrap_lands_before_emit_snapshot_applies() {
        let music = music_id(11);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        let mut lyrics = synced_lyrics(music.clone(), "line");
        lyrics.source_endpoint_id = Some("peer-a".to_string());
        lyrics.source_auth_epoch = Some(1);

        let result = state.apply_response(&guard, lyrics, Some(&music), Some(1), &epochs);

        assert_eq!(result, LyricsLanding::Applied);
        assert!(matches!(state.display_state, PlayerLyricsDisplayState::Ready { .. }));
    }

    #[test]
    fn remote_source_zero_epoch_without_snapshot_fails_closed() {
        let music = music_id(12);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(music.clone(), Some(1), epochs.clone());
        let mut lyrics = synced_lyrics(music.clone(), "line");
        lyrics.source_endpoint_id = Some("peer-a".to_string());
        lyrics.source_auth_epoch = Some(0);

        let result = state.apply_response(&guard, lyrics, Some(&music), Some(1), &epochs);

        assert_eq!(result, LyricsLanding::ClearedRemote);
        assert!(matches!(state.display_state, PlayerLyricsDisplayState::Idle));
    }

    #[test]
    fn metadata_invalidation_covers_displayed_resolved_music_id() {
        let requested = music_id(13);
        let resolved = music_id(14);
        let epochs = LyricsEpochSnapshot { values: Vec::new() };
        let mut state = PlayerLyricsState::default();
        let guard = state.begin_request(requested.clone(), Some(1), epochs.clone());
        let mut lyrics = synced_lyrics(requested.clone(), "line");
        lyrics.resolved_music_id = resolved.clone();
        let result = state.apply_response(&guard, lyrics, Some(&requested), Some(1), &epochs);
        assert_eq!(result, LyricsLanding::Applied);

        state.invalidate_for_music(&resolved);

        assert!(matches!(state.display_state, PlayerLyricsDisplayState::Ready { .. }));
        assert!(!state.request_is_current(&requested, Some(1), &HashMap::new()));
        assert!(state.cache.is_empty());
    }

    #[test]
    fn manual_follow_pause_uses_real_clock_after_sparse_updates() {
        // T1: a real Scroll observer with distinct real/virtual clocks.
        let mut world = World::new();
        let owner = world.spawn_empty().id();
        world.init_resource::<PlayerLyricsState>();
        world.init_resource::<Time>();
        let mut real = Time::<Real>::default();
        real.advance_by(std::time::Duration::from_secs(12));
        world.insert_resource(real);
        world.add_observer(on_player_lyrics_user_scroll);
        world.trigger(ui_widget::Scroll {
            entity: owner,
            delta: Vec2::Y,
            original_delta: Vec2::Y,
            unit: bevy::input::mouse::MouseScrollUnit::Pixel,
            source: ui_widget::ScrollSource::Wheel,
        });
        assert_eq!(
            world
                .resource::<PlayerLyricsState>()
                .interaction
                .follow_paused_until_seconds,
            Some(18.0)
        );
    }

    #[test]
    fn auto_scroll_follow_pauses_and_resumes() {
        let mut state = PlayerLyricsState::default();

        assert!(state.follow_active(0.0));
        state.pause_follow(1.0);
        assert!(!state.follow_active(2.0));
        assert!(!state.follow_active(5.0));
        assert!(state.follow_active(7.0));
        state.pause_follow(8.0);
        state.resume_follow();
        assert!(state.follow_active(8.1));
    }

    #[test]
    fn position_jump_updates_active_block_without_resuming_manual_lyrics_follow() {
        let music = music_id(17);
        let mut lyrics = synced_lyrics(music, "first");
        lyrics.lines = vec![line(1_000, None, "first"), line(6_000, None, "second")];
        let mut state = PlayerLyricsState {
            display_state: PlayerLyricsDisplayState::Ready { lyrics },
            current_signature: Some(LyricsRequestSignature {
                content_revision: Default::default(),
                source_scope: LyricsSourceScope::Local,
                music_id: music_id(17),
                control_authority_revision: None,
                epoch_snapshot: LyricsEpochSnapshot { values: Vec::new() },
            }),
            ..Default::default()
        };
        state.pause_follow(10.0);

        let changed = state
            .sync_ready_projection(Some(&position(6_500, 10_000)))
            .unwrap()
            .1
            .is_some();

        assert!(changed);
        assert_eq!(
            state.cursor.and_then(|cursor| cursor.active_block),
            Some(ActiveLyricsBlock::Active(1))
        );
        assert!(!state.follow_active(11.0));
    }

    #[test]
    fn programmatic_scroll_change_is_consumed_once_without_pausing_follow() {
        let mut state = PlayerLyricsState::default();

        state.mark_programmatic_scroll(240.0);

        assert!(state.consume_programmatic_scroll_change());
        assert!(state.follow_active(2.0));
        assert!(!state.consume_programmatic_scroll_change());
    }

    #[test]
    fn active_line_scroll_target_uses_viewport_content_size_for_scroll_extent() {
        let mut world = World::default();
        let viewport = world
            .spawn((
                PlayerLyricsViewport,
                computed_node(Vec2::new(320.0, 200.0), Vec2::new(320.0, 760.0)),
                ui_transform_y(0.0),
                ScrollPosition(Vec2::ZERO),
            ))
            .id();
        let line = world
            .spawn((
                PlayerLyricsLine,
                computed_node(Vec2::new(320.0, LINE_HEIGHT_PX), Vec2::new(320.0, LINE_HEIGHT_PX)),
                ui_transform_y(318.0),
            ))
            .id();

        let target = lyrics_computed_scroll_target_y(
            world.get::<ComputedNode>(viewport).unwrap(),
            world.get::<UiGlobalTransform>(viewport).unwrap(),
            world.get::<ComputedNode>(line).unwrap(),
            world.get::<UiGlobalTransform>(line).unwrap(),
        )
        .expect("scroll target");

        assert!((target - 318.0).abs() < 0.01);
    }

    #[test]
    fn active_line_scroll_target_uses_layout_scroll_for_scaled_geometry() {
        let mut world = World::default();
        let viewport = world
            .spawn((
                PlayerLyricsViewport,
                scaled_computed_node(Vec2::new(640.0, 400.0), Vec2::new(640.0, 1520.0), 0.5, 400.0),
                ui_transform_y(0.0),
                ScrollPosition(Vec2::new(0.0, 200.0)),
            ))
            .id();
        let line = world
            .spawn((
                PlayerLyricsLine,
                scaled_computed_node(Vec2::new(640.0, 152.0), Vec2::new(640.0, 152.0), 0.5, 0.0),
                ui_transform_y(596.0),
            ))
            .id();

        let target = lyrics_computed_scroll_target_y(
            world.get::<ComputedNode>(viewport).unwrap(),
            world.get::<UiGlobalTransform>(viewport).unwrap(),
            world.get::<ComputedNode>(line).unwrap(),
            world.get::<UiGlobalTransform>(line).unwrap(),
        )
        .expect("scroll target");

        assert!((target - 498.0).abs() < 0.01);
    }

    #[test]
    fn e10_auxiliary_parse_failed_retry_button_reopens_current_request() {
        let mut fixture = visual_lyrics_fixture(1200, 900, None);
        fixture.world.add_observer(on_player_lyrics_retry_requested);
        let display = PlayerLyricsDisplayState::Status {
            music_id: music_id(19),
            status: LyricsStatus::ParseFailed,
        };
        fixture.world.resource_mut::<PlayerLyricsState>().display_state = display.clone();
        replace_lyrics_content(
            &mut fixture.world,
            fixture.content,
            &display,
            None,
            None,
            crate::i18n::build_i18n("en"),
            lyrics_layout_metrics(1200.0, 900.0, 100),
        );
        fixture.world.flush();
        let button = fixture
            .world
            .query_filtered::<Entity, With<Button>>()
            .single(&fixture.world)
            .unwrap();
        assert!(
            fixture
                .world
                .resource::<PlayerLyricsState>()
                .current_signature
                .is_some()
        );
        fixture.world.trigger(TapActivate { entity: button });
        fixture.world.flush();
        assert!(
            fixture
                .world
                .resource::<PlayerLyricsState>()
                .current_signature
                .is_none()
        );
        assert!(fixture.world.resource::<PlayerLyricsState>().in_flight.is_none());
    }

    #[test]
    fn every_lyrics_status_has_player_i18n_key() {
        let zh_cn = include_str!("../../../../assets/locales/zh-CN/player.ftl");
        let en = include_str!("../../../../assets/locales/en/player.ftl");
        for status in [
            LyricsStatus::Synced,
            LyricsStatus::Plain,
            LyricsStatus::Empty,
            LyricsStatus::ParseFailed,
            LyricsStatus::PermissionDenied,
            LyricsStatus::Unsupported,
            LyricsStatus::Unavailable,
        ] {
            let key = lyrics_status_i18n_key(status);
            assert!(key.starts_with("player-lyrics-"));
            assert!(zh_cn.contains(&format!("{key} =")));
            assert!(en.contains(&format!("{key} =")));
        }
        for key in [
            "player-lyrics-loading",
            "player-lyrics-retry",
            "player-lyrics-resume-follow",
        ] {
            assert!(zh_cn.contains(&format!("{key} =")));
            assert!(en.contains(&format!("{key} =")));
        }
    }
    #[test]
    fn music_detail_lyrics_refresh_invalidates_inactive_cache() {
        for refreshed_is_resolved in [false, true] {
            let a = music_id(801);
            let resolved = music_id(802);
            let b = music_id(803);
            let epochs = LyricsEpochSnapshot { values: Vec::new() };
            let mut state = PlayerLyricsState::default();
            let guard = state.begin_request(a.clone(), Some(1), epochs.clone());
            let mut lyrics = synced_lyrics(a.clone(), "old A");
            lyrics.resolved_music_id = resolved.clone();
            state.apply_response(&guard, lyrics, Some(&a), Some(1), &epochs);
            let guard = state.begin_request(b.clone(), Some(1), epochs.clone());
            state.apply_response(&guard, synced_lyrics(b.clone(), "B"), Some(&b), Some(1), &epochs);
            let before = state.display_state.clone();
            let mut app = App::new();
            app.insert_resource(state)
                .init_resource::<CurrentZonePlaybackProjection>();
            app.add_observer(on_music_metadata_updated_for_lyrics);
            let meta = lianyin_share::structs::music::MusicMeta {
                id: if refreshed_is_resolved { resolved } else { a.clone() },
                ..default()
            };
            app.world_mut().trigger(MusicMetadataUpdated(vec![meta].into()));
            let mut state = app.world_mut().resource_mut::<PlayerLyricsState>();
            assert_eq!(state.display_state, before);
            assert!(!state.apply_cached_if_available(&a, Some(1), &epochs));
        }
    }
}

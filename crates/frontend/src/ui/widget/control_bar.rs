//! A single retained ordinary bar projects the controlled zone. Changes to the
//! viewport affect its layout only. Fullscreen and zone cards share the intents.

mod build;
mod colors;
pub(crate) mod handlers;

use bevy::prelude::*;
use lianyin_share::structs::{
    music::{MusicId, MusicListEntryId},
    player_state::ZoneId,
};

use crate::ui::playback_display_clock::PlaybackDisplayClockSet;

pub(crate) use build::build_control_bar;

// ─── Plugin ─────────────────────────────────────────────────────────────────

pub struct ControlBarPlugin;
#[derive(bevy::ecs::system::SystemParam)]
struct ProgressPresentation<'w, 's> {
    bars: Query<'w, 's, Entity, With<UiControlBarProgressRow>>,
    nodes: Query<'w, 's, (Option<&'static Node>, Option<&'static Visibility>), Or<(With<Node>, With<Visibility>)>>,
    parents: Query<'w, 's, &'static ChildOf>,
}
impl ProgressPresentation<'_, '_> {
    fn displayed(&self) -> bool {
        // Data-only/embedded consumers may not have the application's shell root.
        // In the production shell use current presentation, not last frame's
        // computed geometry, so a revealed bar catches up before its first layout.
        self.bars.is_empty()
            || self.bars.iter().any(|bar| {
                std::iter::once(bar)
                    .chain(self.parents.iter_ancestors(bar))
                    .all(|entity| {
                        self.nodes.get(entity).map_or(true, |(node, visibility)| {
                            node.is_none_or(|node| node.display != Display::None)
                                && visibility.is_none_or(|visibility| *visibility != Visibility::Hidden)
                        })
                    })
            })
    }
}
fn progress_displayed(presentation: ProgressPresentation) -> bool {
    presentation.displayed()
}
impl Plugin for ControlBarPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(ControlBarZoneId(String::new()))
            .init_resource::<PlaybackModeInvokeGate>()
            .init_resource::<CurrentPlayingTrack>()
            .init_resource::<CurrentPlayingPlaylistEntry>()
            .init_resource::<ControlBarCoverState>()
            .add_systems(
                Update,
                handlers::sync_control_bar_progress_from_display_clock
                    .in_set(PlaybackDisplayClockSet::Consumers)
                    .after(crate::ui::layout::update_bottom_bar_visibility)
                    .run_if(progress_displayed),
            )
            .add_systems(
                Update,
                (
                    handlers::sync_control_bar_buttons_system.run_if(handlers::button_inputs_changed),
                    colors::sync,
                ),
            )
            .add_observer(handlers::on_player_state_change)
            .add_observer(handlers::on_playback_feedback_changed)
            .add_observer(handlers::on_shared_zone_changed)
            .add_observer(handlers::on_control_authority_changed)
            .add_observer(handlers::on_ctrl_play)
            .add_observer(handlers::on_ctrl_prev)
            .add_observer(handlers::on_ctrl_next)
            .add_observer(handlers::on_ctrl_loop_mode)
            .add_observer(handlers::on_ctrl_order_mode)
            .add_observer(handlers::on_progress_slider_changed)
            .add_observer(handlers::on_progress_interaction_end)
            .add_observer(handlers::on_remote_covers_downloaded_for_control_bar)
            .add_observer(handlers::on_music_metadata_updated_for_control_bar);
        info!("ControlBarPlugin initialized");
    }
}

// ─── UiZoneId: 所有 zone 关联 UI 的标记组件 ────────────────────────────────

/// 标注 UI 实体关联的 Zone ID。
/// 控制栏元素使用当前 zone，弹窗元素使用各自的 zone。
#[derive(Component, Clone, Debug)]
pub struct UiZoneId(pub ZoneId);

// ─── Resource: 统一 zone_id ─────────────────────────────────────────────────

/// 控制栏当前关联的 Zone ID
#[derive(Resource, Clone)]
pub struct ControlBarZoneId(pub ZoneId);

#[derive(Resource, Default, Clone)]
pub(crate) struct PlaybackModeInvokeGate {
    pub(crate) loop_in_flight: bool,
    pub(crate) order_in_flight: bool,
}

/// 当前正在播放的音乐 ID，供音乐列表高亮使用
#[derive(Resource, Default, Clone)]
pub struct CurrentPlayingTrack(pub Option<MusicId>);

#[derive(Resource, Default, Clone)]
pub struct CurrentPlayingPlaylistEntry(pub Option<MusicListEntryId>);

/// 当前控制栏显示的封面状态（用于 RemoteCoversDownloaded 匹配）
#[derive(Resource, Default, Clone)]
pub struct ControlBarCoverState {
    pub zone_id: ZoneId,
    pub cover_hash: String,
}

// ─── Shared Marker Components ───────────────────────────────────────────────

/// Ordinary surfaces that follow the current cover without requesting another decode.
#[derive(Component, Default)]
pub(crate) struct OrdinaryPlaybackColors;

/// 控制栏根容器
#[derive(Component)]
#[require(OrdinaryPlaybackColors)]
pub(crate) struct UiControlBar;

/// 控制栏元素标记（区分控制栏 vs 弹窗元素）
#[derive(Component)]
pub(crate) struct UiControlBarMarker;

#[derive(Component)]
pub(crate) struct UiControlBarCover;

#[derive(Component)]
pub(crate) struct UiControlBarTitle;

#[derive(Component)]
pub(crate) struct UiControlBarArtist;

#[derive(Component)]
pub(crate) struct UiControlBarPlayBtn;

#[derive(Component)]
pub(crate) struct UiControlBarPlayBtnPlaying;

#[derive(Component)]
pub(crate) struct UiControlBarPlayBtnPaused;

#[derive(Component)]
pub(crate) struct UiControlBarPlayBtnLoading;

#[derive(Component)]
#[require(crate::ui::playback_display_clock::PlaybackProgressDisplay)]
pub(crate) struct UiControlBarProgress;

#[derive(Component)]
pub(crate) struct UiControlBarProgressRow;

#[derive(Component)]
pub(crate) struct UiControlBarProgressTotalMs {
    pub total_ms: u64,
}

/// 标记进度条正在被用户拖拽（拖拽期间跳过后端进度更新）
#[derive(Component)]
pub(crate) struct UiControlBarProgressDragging;

// ─── Events ─────────────────────────────────────────────────────────────────

#[derive(Event)]
pub(crate) struct CtrlPlay;

#[derive(Event)]
pub(crate) struct CtrlPrev;

#[derive(Event)]
pub(crate) struct CtrlNext;

#[derive(Event)]
pub(crate) struct CtrlLoopMode;

#[derive(Event)]
pub(crate) struct CtrlOrderMode;

// ─── Helpers ────────────────────────────────────────────────────────────────

/// Reuse the rendered second while still comparing every actual Text target.
#[derive(Default)]
pub(crate) struct PlaybackTimeLabel {
    second: Option<u64>,
    pub(crate) text: String,
}

impl PlaybackTimeLabel {
    pub(crate) fn update(&mut self, milliseconds: u64) {
        let second = Some(milliseconds / 1_000);
        if self.text.is_empty() || self.second != second {
            self.second = second;
            self.text = format_time_ms(milliseconds);
        }
    }

    pub(crate) fn update_total(&mut self, milliseconds: u64) {
        if milliseconds == 0 {
            self.second = None;
            if self.text != "—" {
                self.text = "—".into();
            }
        } else {
            self.update(milliseconds);
        }
    }
}

#[cfg(test)]
mod scan_policy_time_tests {
    use super::PlaybackTimeLabel;

    #[test]
    fn library_scan_policy_unknown_total_does_not_replace_current_zero_or_cache_known_subsecond() {
        let mut current = PlaybackTimeLabel::default();
        let mut total = PlaybackTimeLabel::default();
        current.update(0);
        total.update_total(0);
        assert_eq!(current.text, "0:00");
        assert_eq!(total.text, "—");
        total.update_total(500);
        assert_eq!(total.text, "0:00");
        total.update_total(61_000);
        assert_eq!(total.text, "1:01");
        total.update_total(0);
        assert_eq!(total.text, "—");
    }
}

/// 将毫秒格式化为 m:ss 或 h:mm:ss
pub fn format_time_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, minutes, seconds)
    } else {
        format!("{}:{:02}", minutes, seconds)
    }
}

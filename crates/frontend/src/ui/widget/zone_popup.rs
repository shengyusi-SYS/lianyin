//! Zone 控制弹窗
//!
//! - 普通桌面播放栏和全屏共用按需创建的原生区域面板。
//! - 每个 Zone 项保留完整 `SummaryCard`；`DetailPanel` 仅在展开时构造，隐藏时保留有效正文
//! - 本机传输与音量复用原 Zone 入口；Seek 捕获完整目标与 entry
//! - 设备区只展示设备成员列表，不再展示伪设备音量
//! - popup 继续由 `ZoneListChanged` / `ControlAuthorityChanged` / `PlayerStateChanged` 驱动，
//!   并补接 `DevicesChanged` 做设备成员刷新
//!
//! # 项目结构
//!
//! ```text
//! ZoneItem
//!   ├─ SummaryCard
//!   │   ├─ Zone 名称（显式切 current）
//!   │   ├─ 摘要说明文字
//!   │   ├─ 播放/暂停按钮
//!   │   ├─ Zone 音量
//!   │   └─ 展开按钮
//!   └─ DetailPanel
//!       ├─ 封面 / 标题 / artist
//!       ├─ transport / 进度
//!       └─ 设备成员列表 / 空状态
//! ```
//!
//! # 交互规则
//!
//! - 当前控制的 Zone 默认展开；其它 Zone 可按需展开
//! - 当前控制的 Zone 连同展开区域使用选中背景
//! - 所有 zone 关联的 UI 元素标注 `UiZoneId`

mod build;
mod handlers;
pub(crate) mod native;
pub(crate) mod surface;

#[derive(bevy::prelude::Component)]
#[require(native::NativeExtraExpansion, surface::SurfaceReadGeneration)]
pub(crate) struct NativeZoneSurface;

use bevy::prelude::*;

pub(crate) use build::ZoneSyncDetailView;

pub(crate) use handlers::ZonePopupRoster;
pub(crate) use handlers::apply_zone_popup_player_state;
pub(crate) use handlers::{patch_remote_quick_card, refresh_remote_quick_card, remote_quick_command};

// ─── Plugin ─────────────────────────────────────────────────────────────────

pub struct ZonePopupPlugin;
impl Plugin for ZonePopupPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ZonePopupUiState>()
            .init_resource::<handlers::ZonePopupRoster>()
            .add_observer(handlers::on_remote_quick_input)
            .add_observer(handlers::on_remote_quick_shared_state)
            .add_observer(handlers::initialize_remote_quick_card)
            .add_observer(handlers::initialize_zone_navigation)
            .add_observer(handlers::register_remote_quick_part)
            .add_observer(handlers::on_remote_quick_authority)
            .add_observer(handlers::on_remote_quick_expand)
            .add_observer(handlers::on_zone_list_changed)
            .add_observer(handlers::on_devices_changed)
            .add_observer(handlers::on_zone_sync_changed_popup)
            .add_observer(handlers::on_control_authority_changed_popup)
            .add_observer(handlers::on_toggle_expand)
            .add_observer(handlers::on_popup_vol_slider_changed)
            .add_observer(handlers::on_popup_progress_changed)
            .add_observer(handlers::on_popup_music_metadata_updated)
            .add_observer(handlers::on_popup_player_state_change);
        native::install(app);
        info!("ZonePopupPlugin initialized");
    }
}

#[derive(Resource, Default)]
pub(crate) struct ZonePopupUiState {
    pub expanded_zone_id: Option<String>,
}

pub(crate) fn zone_popup_selection_disabled(can_select_zone: bool) -> bool {
    !can_select_zone
}

pub(crate) fn zone_popup_controls_disabled(can_accept_controls: bool, is_available: bool) -> bool {
    !can_accept_controls || !is_available
}

// ─── Components ─────────────────────────────────────────────────────────────

#[cfg(test)]
#[derive(Component)]
pub struct ZonePopupAnchor;

/// Legacy trigger used by retained regression fixtures.
#[cfg(test)]
#[derive(Component)]
pub(crate) struct ZonePopupTrigger {
    pub mobile: bool,
}

/// 全屏遮罩层（启动时创建，默认隐藏）
#[derive(Component)]
pub struct ZonePopupOverlay;

/// 弹窗面板容器（启动时创建，默认隐藏）
#[derive(Component)]
pub struct ZonePopupPanel;

/// Zone 列表容器

/// 单个 Zone 项容器
#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupItem;

/// Zone 项头部行
#[derive(Component, Default, Clone)]
pub(crate) struct ZoneItemHeader;

#[derive(Component, Default, Clone)]
pub(crate) struct ZoneHeaderSwitchArea;

#[derive(Component, Default, Clone)]
pub(crate) struct ZoneHeaderSecondaryControls;

#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupZoneName;

#[derive(Component, Default, Clone)]
pub(crate) struct ZoneQuickHostLabel;

/// 展开/折叠区域（默认 Display::None）
#[derive(Component, Default, Clone)]
pub(crate) struct ZoneExpandedSection;

/// 头部行中的播放/暂停按钮容器
#[derive(Component, Default, Clone)]
pub(crate) struct ZoneHeaderPlayBtnContainer;

/// The current Zone is already expanded, so its expansion control is hidden.
#[derive(Component, Default, Clone)]
pub(crate) struct ZoneHeaderExpandButton;

/// 展开/折叠请求事件
#[derive(Event)]
pub(crate) struct ToggleExpand {
    pub zone_id: String,
}

/// Zone 弹窗音量滑块
#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupVolumeSlider;

/// Zone 弹窗音量文本
#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupVolumeText;

/// Zone 弹窗进度条
#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupProgressSlider;

/// Zone 弹窗进度 total_ms
#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupProgressTotalMs {
    pub total_ms: u64,
}

/// Zone 弹窗当前时间文本
#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupCurrentTime;

/// Zone 弹窗总时间文本
#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupTotalTime;

#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupProgressRow;

/// Zone 弹窗播放按钮（播放中图标）
#[derive(Component)]
pub(crate) struct ZonePopupPlayBtnPlaying;

/// Zone 弹窗播放按钮（暂停中图标）
#[derive(Component)]
pub(crate) struct ZonePopupPlayBtnPaused;

/// Zone 弹窗歌曲标题
#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupSongTitle;

#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupArtist;

/// Zone 弹窗封面
#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupCover;

#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupDevicesSection;

#[derive(Component, Clone)]
pub(crate) struct ZonePopupConfiguredDeviceIds(pub Vec<String>);

/// 移动端 Zone 底部弹窗面板
#[derive(Component)]
pub struct MobileZonePanel;

/// 移动端 Zone 弹窗切换事件
#[cfg(test)]
#[derive(Event)]
pub struct MobileZoneToggle {
    pub source: Entity,
}

/// The shell binds its existing mobile bar to its panel and shared backdrop.
#[cfg(test)]
#[derive(Component, Clone, Copy)]
pub(crate) struct MobileZoneSurface {
    pub panel: Entity,
    pub overlay: Entity,
}

#[cfg(test)]
#[derive(Component, Clone, Copy)]
pub(crate) struct ZonePopupBackdrop(pub Entity);

#[derive(Event)]
pub(crate) struct DismissZonePopupFamily;

/// Zone 弹窗头部播放按钮（播放中）
#[derive(Component, Default, Clone)]
pub(crate) struct ZoneHeaderPlayBtnPlaying;

/// Zone 弹窗头部播放按钮（暂停中）
#[derive(Component, Default, Clone)]
pub(crate) struct ZoneHeaderPlayBtnPaused;

// ─── Zone 数据 ──────────────────────────────────────────────────────────────

#[derive(Clone, PartialEq)]
pub(crate) struct ZoneItemData {
    pub zone_id: String,
    pub name: String,
    pub playback_state: lianyin_share::structs::player_state::PlaybackState,
    pub playback_control: Option<lianyin_share::structs::player_state::PlaybackControlProjection>,
    pub volume: f32,
    pub can_select_zone: bool,
    pub can_accept_controls: bool,
    pub is_available: bool,
    /// Whether this zone is the current authority zone (drives highlight).
    pub is_authority_current: bool,
    /// Whether this zone's expanded detail section is open (local viewing context).
    pub is_expanded: bool,
    pub current_track_title: Option<String>,
    pub current_track_artist: Option<String>,
    pub device_ids: Vec<String>,
    pub sync_snapshot: Option<lianyin_share::structs::player_state::ZoneSyncSnapshot>,
}

#[derive(Component, Default, Clone)]
pub(crate) struct ZonePopupPlayWaiting;

/// The shortcut owns the full remote identity, independently of the selected Zone.
#[derive(Component, Clone)]
#[require(RemoteQuickParts)]
pub(crate) struct RemoteQuickCard {
    pub(super) observation_generation: u64,
    pub(super) viewer: lianyin_share::EndpointId,
    pub(super) target: lianyin_share::structs::zone_control::ZoneTarget,
    pub(super) membership_id: uuid::Uuid,
    pub(super) snapshot: Option<std::sync::Arc<lianyin_share::structs::zone_control::ZoneSharedSnapshot>>,
}

#[derive(Clone)]
pub(crate) enum RemoteQuickAction {
    Toggle,
    Previous,
    Next,
    Seek {
        entry: lianyin_share::structs::zone_control::ZoneEntryIntent,
        position_ms: u64,
    },
    Volume(f32),
}

#[derive(Component)]
pub(crate) struct RemoteQuickUnavailable;

#[derive(Component, Default, Clone)]
pub(crate) struct RemoteQuickExpanded(pub bool);

#[derive(Event)]
pub(crate) struct ToggleRemoteQuick(pub Entity);

#[derive(Component)]
pub(crate) struct RemoteQuickSeekDrag {
    entry: lianyin_share::structs::zone_control::ZoneEntryIntent,
    total_ms: u64,
}

#[derive(Event)]
pub(crate) struct RemoteQuickInput {
    owner: Entity,
    action: RemoteQuickAction,
}

#[derive(Component, FromTemplate, Clone)]
pub(crate) struct RemoteQuickPart {
    pub(super) owner: Entity,
    kind: RemoteQuickPartKind,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum RemoteQuickPartKind {
    #[default]
    Play,
    Pause,
    Volume,
    VolumeText,
    Previous,
    Next,
    Progress,
    CurrentTime,
    TotalTime,
    Title,
    Artist,
    Cover,
    Status,
    Outputs,
    Expanded,
    Expand,
    Track,
    ProgressRow,
    Select,
    Host,
}

/// Creation-time UI entity handles; no playback or membership authority.
#[derive(Component, Default)]
pub(crate) struct RemoteQuickParts(Vec<(Entity, RemoteQuickPartKind)>);

#[derive(Component)]
pub(crate) struct RemoteQuickDisplayedNumber(u64);

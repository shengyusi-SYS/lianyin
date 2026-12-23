use std::collections::HashMap;

use bevy::{
    ecs::{
        bundle::Bundle,
        component::Component,
        observer::On,
        query::{Or, With},
        system::Query,
        world::EntityMut,
    },
    prelude::{Color, Mut, TextColor},
    ui::widget::Text,
    ui::{Display, Node},
};
use lianyin_share::structs::library::{LibraryId, RootLibraryScrapeStatsSnapshot};
use tracing::debug;

use crate::ui::ui_event::{ScanProgress, ScanProgressType};

#[derive(Component)]
pub struct UiMusicCount {
    pub id: LibraryId,
}

#[derive(Component)]
pub struct UiFolderCount {
    pub id: LibraryId,
    summary_suffix: Option<String>,
}

impl UiFolderCount {
    pub fn text(&self, count: u64) -> String {
        match (&self.summary_suffix, count) {
            (Some(_), 0) => String::new(),
            (Some(suffix), _) => format!("· {count} {suffix}"),
            (None, _) => count.to_string(),
        }
    }
}

#[derive(Component)]
pub struct UiFolderScan {
    pub id: LibraryId,
    caption: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootStatKind {
    Total,
    Direct,
    Completed,
    Failed,
}

impl RootStatKind {
    #[cfg(test)]
    pub fn text_token(self) -> ui_widget::ThemeToken {
        match self {
            Self::Total => ui_widget::tokens::TEXT_PRIMARY,
            Self::Direct => ui_widget::tokens::TEXT_MUTED,
            Self::Completed => ui_widget::tokens::COLOR_SUCCESS,
            Self::Failed => ui_widget::tokens::COLOR_WARNING,
        }
    }
}

#[derive(Component)]
pub struct UiRootStats {
    pub id: LibraryId,
    pub kind: RootStatKind,
}

pub fn use_music_count(val: u64, id: LibraryId, style: impl Bundle) -> impl Bundle {
    (UiMusicCount { id }, style, Text::new(format!("{val}")))
}

pub fn use_folder_count(val: u64, id: LibraryId, style: impl Bundle) -> impl Bundle {
    (
        UiFolderCount {
            id,
            summary_suffix: None,
        },
        style,
        Text::new(format!("{val}")),
    )
}

pub fn use_folder_summary(val: u64, id: LibraryId, suffix: String, style: impl Bundle) -> impl Bundle {
    let marker = UiFolderCount {
        id,
        summary_suffix: Some(suffix),
    };
    let text = Text::new(marker.text(val));
    (marker, style, text)
}

pub fn use_folder_scan(is_scanning: bool, id: LibraryId, caption: String) -> impl Bundle {
    let text = Text::new(if is_scanning { caption.clone() } else { String::new() });
    (
        UiFolderScan { id, caption },
        ui_widget::ui_text_font(12.0),
        TextColor(scan_color(is_scanning)),
        Node {
            display: if is_scanning { Display::Flex } else { Display::None },
            ..Default::default()
        },
        text,
    )
}

fn scan_color(is_scanning: bool) -> Color {
    Color::Srgba(if is_scanning {
        bevy::color::Srgba::rgb_u8(234, 179, 8)
    } else {
        bevy::color::Srgba::rgb_u8(75, 85, 99)
    })
}

pub fn root_stat_value(snapshot: &RootLibraryScrapeStatsSnapshot, kind: RootStatKind) -> u64 {
    match kind {
        RootStatKind::Total => snapshot.total_count,
        RootStatKind::Direct => snapshot.direct_count,
        RootStatKind::Completed => snapshot.completed_count,
        RootStatKind::Failed => snapshot.failed_count,
    }
}

pub fn root_stats_values(root_stats: Option<&RootLibraryScrapeStatsSnapshot>, fallback_music_count: u64) -> [u64; 4] {
    root_stats
        .map(|stats| {
            [
                stats.total_count,
                stats.direct_count,
                stats.completed_count,
                stats.failed_count,
            ]
        })
        .unwrap_or([fallback_music_count, fallback_music_count, 0, 0])
}

pub fn use_root_stat_value(val: u64, id: LibraryId, kind: RootStatKind, style: impl Bundle) -> impl Bundle {
    (UiRootStats { id, kind }, style, Text::new(format!("{val}")))
}

fn set_count_text(mut text: Mut<'_, Text>, value: u64) {
    let next = value.to_string();
    if text.as_str() != next {
        text.0 = next;
    }
}

/// Preserve the existing scan colors and font, but only write actual changes.
pub(crate) fn update_scan_status(mut entity: EntityMut<'_>, is_scanning: bool) {
    let Some(state) = entity.get::<UiFolderScan>() else {
        return;
    };
    let next = if is_scanning { &state.caption } else { "" };
    let new_text = entity
        .get::<Text>()
        .filter(|text| text.as_str() != next)
        .map(|_| next.to_owned());
    if let Some(next) = new_text
        && let Some(mut text) = entity.get_mut::<Text>()
    {
        text.0 = next;
    }
    let display = if is_scanning { Display::Flex } else { Display::None };
    if let Some(mut node) = entity.get_mut::<Node>()
        && node.display != display
    {
        node.display = display;
    }
    let color = scan_color(is_scanning);
    if let Some(mut current) = entity.get_mut::<TextColor>() {
        if current.0 != color {
            current.0 = color;
        }
    }
}

pub fn on_scan_progress(
    ev: On<ScanProgress>,
    mut query: Query<EntityMut, Or<(With<UiMusicCount>, With<UiFolderCount>, With<UiFolderScan>)>>,
) {
    let ScanProgressType::Library(libs) = &ev.t else {
        return;
    };
    debug!("Updating UI with library scan progress");
    let progress: HashMap<_, _> = libs.iter().map(|lib| (lib.library_id.as_str(), lib)).collect();
    for mut entity in &mut query {
        if let Some(lib) = entity
            .get::<UiMusicCount>()
            .and_then(|marker| progress.get(marker.id.as_str()))
        {
            if let Some(text) = entity.get_mut::<Text>() {
                set_count_text(text, lib.music_count);
            }
        }
        if let Some((marker, lib)) = entity
            .get::<UiFolderCount>()
            .and_then(|marker| progress.get(marker.id.as_str()).map(|lib| (marker, lib)))
        {
            let next = marker.text(lib.folder_count);
            if let Some(mut text) = entity.get_mut::<Text>()
                && text.as_str() != next
            {
                text.0 = next;
            }
        }
        if let Some(lib) = entity
            .get::<UiFolderScan>()
            .and_then(|marker| progress.get(marker.id.as_str()))
        {
            update_scan_status(entity, lib.is_scanning);
        }
    }
}

pub(crate) fn apply_root_stats<'a>(
    mut entity: EntityMut<'_>,
    lookup: impl Fn(&str) -> Option<&'a RootLibraryScrapeStatsSnapshot>,
) {
    if let Some(marker) = entity.get::<UiFolderScan>() {
        if let Some(snapshot) = lookup(&marker.id) {
            update_scan_status(entity, snapshot.is_busy);
        }
    } else if let Some(marker) = entity.get::<UiRootStats>()
        && let Some(snapshot) = lookup(&marker.id)
    {
        let value = root_stat_value(snapshot, marker.kind);
        if let Some(text) = entity.get_mut::<Text>() {
            set_count_text(text, value);
        }
    }
}

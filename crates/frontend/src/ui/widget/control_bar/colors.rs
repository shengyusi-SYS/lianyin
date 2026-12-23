use bevy::prelude::*;
use bevy_flair::prelude::InlineStyle;
use ui_widget::UiTheme;

use crate::ui::{
    view::player::{CoverPalette, ordinary_playback_colors},
    widget::playback_cover::{PendingPlaybackCover, PlaybackCoverBinding},
};

use super::{ControlBarCoverState, OrdinaryPlaybackColors, UiControlBarCover};

pub(super) fn sync(
    mut commands: Commands,
    theme: Option<Res<UiTheme>>,
    current: Res<ControlBarCoverState>,
    covers: Query<(Option<&PlaybackCoverBinding>, Option<&PendingPlaybackCover>), With<UiControlBarCover>>,
    surfaces: Query<(Entity, Has<InlineStyle>), With<OrdinaryPlaybackColors>>,
    mut previous: Local<(String, Option<CoverPalette>)>,
) {
    let Some(theme) = theme else { return };
    // The bar and the listening card share one wash. Don't flash the app theme
    // between the image request and its palette, including a decoded cache hit.
    let mut palette = None;
    for (binding, loading) in &covers {
        if let Some(binding) = binding.filter(|b| b.matches(&current.zone_id, &current.cover_hash)) {
            if let Some(ready) = binding.palette {
                palette = Some(ready);
                break;
            }
        } else if !loading.is_some_and(|request| request.matches(&current.zone_id, &current.cover_hash)) {
            continue;
        }
        if previous.0 == current.zone_id {
            palette = previous.1;
        }
    }
    let changed = previous.1 != palette || theme.is_changed();
    if previous.0 != current.zone_id {
        previous.0.clone_from(&current.zone_id);
    }
    previous.1 = palette;
    let mut style = None;
    for (surface, installed) in &surfaces {
        if changed || !installed {
            let style = style.get_or_insert_with(|| ordinary_playback_colors(palette, &theme));
            commands.entity(surface).insert(style.clone());
        }
    }
}

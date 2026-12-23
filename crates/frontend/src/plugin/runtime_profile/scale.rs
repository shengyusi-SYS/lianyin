//! Opt-in numeric observations for scale handoffs, without media or user text.
use std::time::{Duration, Instant};

use bevy::{prelude::*, text::TextLayoutInfo, ui::ComputedUiRenderTargetInfo};
use bevy_flair::prelude::ClassList;

pub(super) fn install(app: &mut App) {
    // Keep this observer out of the layout schedule: adding a reader there can
    // change the schedule order of the very handoff being diagnosed.
    app.add_systems(Last, observe);
}

fn observe(
    scale: Res<UiScale>,
    texts: Query<(
        &ClassList,
        &TextFont,
        &ComputedNode,
        &ComputedUiRenderTargetInfo,
        Option<&TextLayoutInfo>,
    )>,
    mut previous: Local<Option<Instant>>,
) {
    let now = Instant::now();
    if previous.is_some_and(|last| now.duration_since(last) < Duration::from_secs(2)) {
        return;
    }
    *previous = Some(now);
    for (classes, font, node, target, layout) in &texts {
        let role = ["player-title", "player-brand", "player-meta"]
            .into_iter()
            .find(|role| classes.contains(*role));
        if let Some(role) = role {
            info!(
                role,
                ui_scale = scale.0,
                font_size = ?font.font_size,
                node_inverse_scale = node.inverse_scale_factor,
                target_scale = target.scale_factor(),
                layout_scale = ?layout.map(|layout| layout.scale_factor),
                size = ?node.size(),
                "PERF_SCALE_HANDOFF"
            );
        }
    }
}

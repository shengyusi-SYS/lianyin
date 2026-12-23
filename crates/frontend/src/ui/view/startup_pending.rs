//! Waiting feedback only. Business access remains gated by the lifecycle owner.

use super::startup_frame;
use bevy::prelude::*;
use lianyin_share::startup_diagnostics::{StartupOutcomeClass, StartupPhase, trace_startup_milestone};
use ui_widget::{ThemeBackgroundColor, tokens};

use crate::{
    i18n::I18n,
    plugin::{
        safe_area::{
            SafeAreaFrame, SafeAreaInsets, SafeAreaObservationGate, safe_area_bottom_spacer, safe_area_top_spacer,
        },
        ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst},
    },
};

#[derive(Component)]
pub(crate) struct StartupPendingRoot;

pub(crate) fn spawn(
    mut commands: Commands,
    i18n: Res<I18n>,
    icons: Option<Res<crate::plugin::svg_icon::ResSvgIcons>>,
    insets: Res<SafeAreaInsets>,
    mut burst: ResMut<UiRedrawBurst>,
) {
    commands.spawn((
        StartupPendingRoot,
        Name::new("startup_pending"),
        Node {
            position_type: PositionType::Absolute,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            flex_direction: FlexDirection::Column,
            overflow: Overflow::hidden(),
            ..default()
        },
        ThemeBackgroundColor(tokens::WINDOW_BG),
        Pickable::IGNORE,
        children![
            safe_area_top_spacer(insets.structural_top),
            (
                SafeAreaFrame,
                SafeAreaObservationGate,
                Node {
                    width: Val::Percent(100.0),
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: Val::Percent(0.0),
                    min_height: Val::Px(0.0),
                    flex_direction: FlexDirection::Column,
                    align_items: AlignItems::Center,
                    overflow: Overflow::hidden(),
                    ..default()
                },
                children![(
                    startup_frame::column(),
                    children![
                        startup_frame::brand(
                            i18n.t("startup-app-name"),
                            icons.as_ref().map(|i| i.icons.lianyin_icon())
                        ),
                        (
                            Node {
                                margin: UiRect::vertical(Val::Auto),
                                justify_content: JustifyContent::Center,
                                ..default()
                            },
                            children![startup_frame::status(
                                icons.as_ref().map(|i| i.icons.loader_circle()),
                                Text::new(i18n.t("startup-pending"))
                            )]
                        ),
                    ],
                )],
            ),
            safe_area_bottom_spacer(insets.structural_bottom),
        ],
    ));
    request_ui_redraw_burst(&mut burst, "startup_pending");
}

pub(crate) fn cleanup(mut commands: Commands, roots: Query<Entity, With<StartupPendingRoot>>) {
    for root in &roots {
        commands.entity(root).despawn();
    }
}

pub(crate) fn trace_layout(
    roots: Query<(&ComputedNode, &InheritedVisibility), With<StartupPendingRoot>>,
    mut recorded: Local<bool>,
) {
    if !*recorded
        && roots
            .iter()
            .any(|(node, visibility)| visibility.get() && node.size().min_element() > 0.0)
    {
        // Layout is observable here; actual presentation is checked in the host.
        trace_startup_milestone(StartupPhase::FrontendStartupFeedbackLaidOut, StartupOutcomeClass::Ok);
        *recorded = true;
    }
}

//! Shared library/review window geometry. Business owners supply the three regions.

use bevy::prelude::*;
use ui_widget::{ThemeBorderColor, ThemeTextColor, tokens};

use crate::plugin::svg_icon::SvgIconsArc;

#[derive(Component)]
pub(super) struct StatisticNumber;
#[derive(Component)]
pub(super) struct HeaderTitle;
#[derive(Component)]
pub(super) struct InboxHeaderTitle;
#[derive(Component)]
pub(super) struct MetadataInboxBody;
#[derive(Component)]
pub(super) enum MetadataInboxPart {
    ListHead,
    SelectAll,
    Selection,
    Actions,
    BatchAction,
}
#[derive(Component)]
pub(super) struct HeaderSubtitle;
#[derive(Component)]
pub(super) struct HeaderCover;

#[derive(Component, Clone, Copy)]
pub(super) struct WindowParts {
    pub root: Entity,
    pub header: Entity,
    pub body: Entity,
    pub footer: Entity,
}

pub(super) fn window(commands: &mut Commands, layer: Entity, width: f32) -> (Entity, WindowParts) {
    let (root, panel, slots) = ui_widget::spawn_dialog_slots(commands, layer, width);
    let parts = WindowParts {
        root,
        header: slots.header,
        body: slots.body,
        footer: slots.footer,
    };
    commands.entity(panel).insert(Name::new("catalog_dialog_panel"));
    commands.entity(parts.header).insert(Name::new("catalog_dialog_header"));
    commands.entity(parts.body).insert(Name::new("catalog_dialog_body"));
    commands.entity(parts.footer).insert(Name::new("catalog_dialog_footer"));
    commands.entity(panel).insert(parts);
    (root, parts)
}

pub(super) fn text(value: String, size: f32, color: ui_widget::ThemeToken) -> impl Bundle {
    (
        Text::new(value),
        TextFont {
            font_size: bevy::text::FontSize::Px(size),
            weight: if size == 18.0 || size == 22.0 {
                FontWeight::SEMIBOLD
            } else if size == 24.0 {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            },
            ..default()
        },
        ui_widget::ThemedText,
        bevy::app::PropagateOver::<TextColor>::default(),
        bevy::app::PropagateOver::<TextFont>::default(),
        ThemeTextColor(color),
    )
}

pub(super) fn header(
    parent: &mut ChildSpawner,
    title: String,
    subtitle: String,
    cover: Option<String>,
    icons: SvgIconsArc,
    close: String,
) {
    render_header(parent, title, subtitle, cover, icons, close, false);
}

pub(super) fn inbox_header(parent: &mut ChildSpawner, title: String, icons: SvgIconsArc, close: String) {
    render_header(parent, title, String::new(), None, icons, close, true);
}

fn render_header(
    parent: &mut ChildSpawner,
    title: String,
    subtitle: String,
    cover: Option<String>,
    icons: SvgIconsArc,
    close: String,
    inbox: bool,
) {
    if let Some(cover) = cover {
        parent.spawn((
            super::super::lib_item::library_cover_bundle(icons.clone(), cover, 48.0),
            HeaderCover,
        ));
    }
    parent
        .spawn(Node {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::Percent(0.0),
            min_width: Val::Px(0.0),
            row_gap: Val::Px(4.0),
            column_gap: Val::Px(4.0),
            ..default()
        })
        .with_children(|copy| {
            let mut title = copy.spawn((
                text(
                    title,
                    if inbox { 22.0 } else { 18.0 },
                    if inbox { tokens::ZONE_TEXT } else { tokens::TEXT_PRIMARY },
                ),
                HeaderTitle,
            ));
            if inbox {
                title.insert(InboxHeaderTitle);
            }
            if !subtitle.is_empty() {
                copy.spawn((text(subtitle, 11.0, tokens::TEXT_MUTED), HeaderSubtitle));
            }
        });
    parent.spawn(ui_widget::design_system::dialog_close_button(Some(close), icons.x()));
}

pub(super) fn stat_row(parent: &mut ChildSpawner, values: [(String, String); 4], ended: bool) {
    parent
        .spawn((
            Node {
                display: Display::Flex,
                column_gap: Val::Px(10.0),
                padding: UiRect {
                    top: Val::Px(20.0),
                    bottom: Val::Px(if ended { 26.0 } else { 20.0 }),
                    ..default()
                },
                border: if ended {
                    UiRect::top(Val::Px(1.0))
                } else {
                    UiRect::bottom(Val::Px(1.0))
                },
                flex_shrink: 0.0,
                ..default()
            },
            ThemeBorderColor(tokens::BORDER),
        ))
        .with_children(|row| {
            for (value, label) in values {
                row.spawn(Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: Val::Percent(0.0),
                    min_width: Val::Px(0.0),
                    row_gap: Val::Px(4.0),
                    column_gap: Val::Px(4.0),
                    ..default()
                })
                .with_children(|tile| {
                    tile.spawn((text(value, 24.0, tokens::TEXT_PRIMARY), StatisticNumber));
                    tile.spawn(text(label, 10.0, tokens::TEXT_SECONDARY));
                });
            }
        });
}

pub(super) fn adapt_windows(
    breakpoint: Option<Res<crate::ui::viewport::ViewportSize>>,
    insets: Option<Res<crate::plugin::safe_area::SafeAreaInsets>>,
    observation: Option<Res<crate::plugin::safe_area::SafeAreaObservationState>>,
    windows: Query<(Entity, &WindowParts), With<ui_widget::DialogContainer>>,
    inboxes: Query<(), With<MetadataInboxBody>>,
    inbox_parts: Query<(Entity, &MetadataInboxPart)>,
    mut nodes: Query<&mut Node>,
    mut fonts: Query<
        (
            &mut TextFont,
            Has<HeaderTitle>,
            Has<HeaderSubtitle>,
            Has<InboxHeaderTitle>,
        ),
        Or<(With<StatisticNumber>, With<HeaderTitle>, With<HeaderSubtitle>)>,
    >,
    covers: Query<Entity, With<HeaderCover>>,
) {
    let mobile = breakpoint.is_some_and(|breakpoint| *breakpoint < crate::ui::viewport::ViewportSize::Medium);
    let safe = insets
        .zip(observation)
        .map(|(i, o)| crate::plugin::safe_area::effective_insets(&i, &o))
        .unwrap_or_default();
    for (panel, parts) in &windows {
        let inbox = inboxes.contains(parts.body);
        let x = Val::Px(if mobile { if inbox { 20.0 } else { 18.0 } } else { 24.0 });
        if let Ok(mut node) = nodes.get_mut(parts.root) {
            let padding = UiRect {
                top: Val::Px(safe.structural_top.max(safe.navigation_top)),
                bottom: Val::Px(safe.structural_bottom.max(safe.navigation_bottom)),
                left: Val::Px(safe.structural_left.max(safe.navigation_left)),
                right: Val::Px(safe.structural_right.max(safe.navigation_right)),
            };
            if node.padding != padding {
                node.padding = padding;
            }
        }
        if let Ok(mut node) = nodes.get_mut(panel) {
            let radius = BorderRadius::all(Val::Px(if mobile { 13.0 } else { 16.0 }));
            if node.border_radius != radius {
                node.border_radius = radius;
            }
        }
        let (header_top, header_bottom, body_top, body_bottom, footer_top, footer_bottom) = if inbox {
            if mobile {
                (20.0, 12.0, 8.0, 20.0, 12.0, 12.0)
            } else {
                (24.0, 16.0, 8.0, 24.0, 16.0, 16.0)
            }
        } else if mobile {
            (18.0, 17.0, 0.0, 0.0, 14.0, 17.0)
        } else {
            (22.0, 20.0, 0.0, 0.0, 16.0, 20.0)
        };
        for (entity, top, bottom) in [
            (parts.header, header_top, header_bottom),
            (parts.body, body_top, body_bottom),
            (parts.footer, footer_top, footer_bottom),
        ] {
            if let Ok(mut node) = nodes.get_mut(entity) {
                let padding = UiRect {
                    left: x,
                    right: x,
                    top: Val::Px(top),
                    bottom: Val::Px(bottom),
                };
                if node.padding != padding {
                    node.padding = padding;
                }
                if inbox && entity == parts.footer {
                    let direction = if mobile {
                        FlexDirection::Column
                    } else {
                        FlexDirection::Row
                    };
                    let align = if mobile {
                        AlignItems::Stretch
                    } else {
                        AlignItems::Center
                    };
                    if node.flex_direction != direction {
                        node.flex_direction = direction;
                    }
                    if node.align_items != align {
                        node.align_items = align;
                    }
                }
            }
        }
    }
    for (entity, part) in &inbox_parts {
        let Ok(mut node) = nodes.get_mut(entity) else { continue };
        match part {
            MetadataInboxPart::ListHead => {
                let height = px(if mobile { 61 } else { 53 });
                if node.min_height != height {
                    node.min_height = height;
                }
            }
            MetadataInboxPart::SelectAll => {
                let margin = UiRect::vertical(px(if mobile { 0 } else { -4 }));
                if node.min_height != px(44) {
                    node.min_height = px(44);
                }
                if node.margin != margin {
                    node.margin = margin;
                }
            }
            MetadataInboxPart::Selection => {
                let direction = if mobile {
                    FlexDirection::Row
                } else {
                    FlexDirection::Column
                };
                let width = if mobile { percent(100) } else { Val::Auto };
                let justify = if mobile {
                    JustifyContent::SpaceBetween
                } else {
                    JustifyContent::FlexStart
                };
                let grow = if mobile { 0.0 } else { 1.0 };
                if node.flex_direction != direction {
                    node.flex_direction = direction;
                }
                if node.width != width {
                    node.width = width;
                }
                if node.justify_content != justify {
                    node.justify_content = justify;
                }
                if node.flex_grow != grow {
                    node.flex_grow = grow;
                }
            }
            MetadataInboxPart::Actions => {
                let width = if mobile { percent(100) } else { Val::Auto };
                if node.width != width {
                    node.width = width;
                }
            }
            MetadataInboxPart::BatchAction => {
                let grow = if mobile { 1.0 } else { 0.0 };
                if node.flex_grow != grow {
                    node.flex_grow = grow;
                }
            }
        }
    }
    for (mut font, title, subtitle, inbox_title) in &mut fonts {
        let size = bevy::text::FontSize::Px(if inbox_title {
            if mobile { 20.0 } else { 22.0 }
        } else if title {
            if mobile { 16.0 } else { 18.0 }
        } else if subtitle {
            if mobile { 10.0 } else { 11.0 }
        } else if mobile {
            22.0
        } else {
            24.0
        });
        if font.font_size != size {
            font.font_size = size;
        }
    }
    for cover in &covers {
        if let Ok(mut node) = nodes.get_mut(cover) {
            let size = Val::Px(if mobile { 43.0 } else { 48.0 });
            if node.width != size {
                node.width = size;
            }
            if node.height != size {
                node.height = size;
            }
        }
    }
}

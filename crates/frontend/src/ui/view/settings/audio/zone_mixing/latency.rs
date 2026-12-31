use std::num::NonZeroU32;

use bevy::{
    prelude::*,
    text::EditableTextFilter,
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::audio_input::ZoneLatencyLimit;
use ui_widget::{TextInputProps, TextInputValue, design_system as ds, dialog_input};

use super::{MixingPane, save, set_disabled};
use crate::{
    i18n::I18n,
    ui::{playback_projection::output_names::ZoneOutputNames, player_state_cache::PlayerStateCache},
};

#[derive(Component)]
pub(crate) struct LatencyField {
    owner: Entity,
    binding: Option<ZoneLatencyLimit>,
}

#[derive(Component)]
pub(crate) struct ApplyLimit(Entity);

#[derive(Component)]
pub(crate) struct LatencyNotice(Entity);

pub(super) fn row(owner: Entity, i18n: &I18n) -> impl Bundle + use<> {
    let label = i18n.t("settings-audio-latency-limit");
    let hint = i18n.t("settings-audio-latency-hint");
    let automatic = i18n.t("settings-audio-latency-auto");
    let apply = i18n.t("save");
    (
        Node::default(),
        ClassList::new("zone-mixing-row"),
        Children::spawn(SpawnWith(move |row: &mut ChildSpawner| {
            row.spawn((
                Node::default(),
                ClassList::new("zone-mixing-copy"),
                children![
                    (Text::new(label), ClassList::new("zone-mixing-label")),
                    (Text::new(hint), ClassList::new("zone-detail-status")),
                ],
            ));
            row.spawn((
                Node::default(),
                ClassList::new("zone-mixing-controls zone-latency-controls"),
                Children::spawn(SpawnWith(move |line: &mut ChildSpawner| {
                    let field = line
                        .spawn((
                            LatencyField { owner, binding: None },
                            bevy::ui_widgets::SelectAllOnFocus,
                            dialog_input(TextInputProps {
                                placeholder: automatic,
                                width: Val::Px(104.0),
                                max_characters: Some(10),
                                filter: Some(EditableTextFilter::new(|ch| ch.is_ascii_digit())),
                                ..default()
                            }),
                        ))
                        .id();
                    line.spawn((
                        ds::labelled_button(apply, ds::ButtonKind::Secondary, None),
                        ApplyLimit(field),
                        InteractionDisabled,
                        observe(on_save),
                    ));
                })),
            ));
            row.spawn((
                LatencyNotice(owner),
                Text::default(),
                Node {
                    display: Display::None,
                    ..default()
                },
                ClassList::new("zone-detail-status zone-latency-notice"),
            ));
        })),
    )
}

fn parse(value: &str) -> Option<ZoneLatencyLimit> {
    if value.is_empty() {
        Some(ZoneLatencyLimit::Auto)
    } else {
        value.parse::<NonZeroU32>().ok().map(ZoneLatencyLimit::Milliseconds)
    }
}

fn on_save(
    event: On<Activate>,
    buttons: Query<&ApplyLimit>,
    fields: Query<(&LatencyField, &TextInputValue)>,
    mut commands: Commands,
) {
    let Ok(button) = buttons.get(event.event_target()) else {
        return;
    };
    let Ok((field, text)) = fields.get(button.0) else {
        return;
    };
    let (Some(_), Some(limit)) = (field.binding, parse(&text.0)) else {
        return;
    };
    let owner = field.owner;
    commands.queue(move |world: &mut World| save(world, owner, None, Some(limit)));
}

pub(crate) fn sync(
    panes: Query<&MixingPane>,
    cache: Res<PlayerStateCache>,
    i18n: Res<I18n>,
    mut commands: Commands,
    mut fields: Query<(&mut LatencyField, &mut TextInputValue)>,
    buttons: Query<(Entity, &ApplyLimit, Has<InteractionDisabled>)>,
    output_names: Query<&ZoneOutputNames>,
    mut notices: Query<(&LatencyNotice, &mut Text, &mut Node)>,
) {
    for (entity, button, disabled) in &buttons {
        let Ok((mut field, mut text)) = fields.get_mut(button.0) else {
            continue;
        };
        let Ok(pane) = panes.get(field.owner) else { continue };
        let inputs = cache.zone_audio_inputs(&pane.zone_id);
        let binding = inputs.map(|inputs| inputs.mixing.latency_limit);
        if field.binding != binding {
            field.binding = binding;
            text.0 = match binding {
                Some(ZoneLatencyLimit::Milliseconds(ms)) => ms.to_string(),
                _ => String::new(),
            };
        }
        let editable = binding.is_some_and(|current| parse(&text.0).is_some_and(|draft| draft != current));
        set_disabled(&mut commands, entity, disabled, pane.busy || !editable);
    }
    for (notice, mut text, mut node) in &mut notices {
        let Ok(pane) = panes.get(notice.0) else { continue };
        let inputs = cache.zone_audio_inputs(&pane.zone_id);
        let label = inputs
            .filter(|inputs| !inputs.latency_muted_outputs.is_empty())
            .map(|inputs| {
                let names = inputs
                    .latency_muted_outputs
                    .iter()
                    .map(|id| {
                        output_names
                            .iter()
                            .find_map(|directory| directory.names.get(id).map(String::as_str))
                    })
                    .collect::<Option<Vec<_>>>();
                let mut args = fluent_bundle::FluentArgs::new();
                if let Some(names) = names {
                    args.set("outputs", names.join(" · "));
                    i18n.t_args("settings-audio-latency-muted", &args)
                } else {
                    args.set("count", inputs.latency_muted_outputs.len() as i64);
                    i18n.t_args("settings-audio-latency-muted-count", &args)
                }
            })
            .unwrap_or_default();
        let display = if label.is_empty() { Display::None } else { Display::Flex };
        if node.display != display {
            node.display = display;
        }
        if text.0 != label {
            text.0 = label;
        }
    }
}

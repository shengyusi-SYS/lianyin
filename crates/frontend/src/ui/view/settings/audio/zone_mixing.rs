//! Mixing controls for one locally hosted zone.
pub(crate) mod latency;
use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Slider, SliderValue, TrackClick, ValueChange},
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    audio_input::{ZoneAudioInputs, ZoneLatencyLimit, ZoneMixingSettings},
    invoke::{GetZoneAudioInputsInvoke, InvokeSenderTrait, SetZoneMixingInvoke},
    player_state::{DEFAULT_ZONE_ID, ZoneId},
};
use ui_widget::design_system as ds;
use uuid::Uuid;

use crate::{
    i18n::I18n,
    plugin::AsyncTask,
    ui::{player_state_cache::PlayerStateCache, ui_event::WarningEvent},
};

#[derive(Component)]
pub(crate) struct MixingPane {
    zone_id: ZoneId,
    busy: bool,
    preview: Option<u8>,
}
#[derive(Component)]
pub(crate) struct BackgroundSlider(Entity, Entity);
pub(crate) fn panel(zone_id: ZoneId, i18n: I18n) -> impl Bundle {
    let has_latency_limit = zone_id != DEFAULT_ZONE_ID;
    (
        Node::default(),
        ClassList::new("zone-mixing"),
        MixingPane {
            zone_id,
            busy: true,
            preview: None,
        },
        Children::spawn(SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
            let owner = parent.target_entity();
            let label = i18n.t("settings-audio-mixing-background");
            parent.spawn((
                Text::new(i18n.t("settings-audio-playback-adjustments")),
                ClassList::new("zone-settings-heading"),
            ));
            let background = parent.spawn((Node::default(), ClassList::new("zone-mixing-row"))).id();
            let world = parent.world_mut();
            world.spawn((
                Text::new(label.clone()),
                ClassList::new("zone-mixing-copy zone-mixing-label"),
                ChildOf(background),
            ));
            let controls = world
                .spawn((
                    Node::default(),
                    ClassList::new("zone-mixing-controls"),
                    ChildOf(background),
                ))
                .id();
            let percent = world
                .spawn((
                    Text::new("25%"),
                    TextLayout::new(Justify::Right, bevy::text::LineBreak::NoWrap),
                    ClassList::new("zone-mixing-percent"),
                ))
                .id();
            let options = ds::SliderOptions {
                label,
                step: 1.0,
                precision: 0,
            };
            let slider = bsn! {
                @ds::slider_with_options(25.0, 0.0, 100.0, options)
                Slider { track_click: TrackClick::Drag }
            };
            match world.spawn_scene(slider) {
                Ok(mut slider) => {
                    slider
                        .insert((ChildOf(controls), BackgroundSlider(owner, percent), InteractionDisabled))
                        .observe(on_percent)
                        .observe(on_cancel);
                }
                Err(error) => error!(?error, "could not mount the background volume slider"),
            }
            world.entity_mut(percent).insert(ChildOf(controls));
            if has_latency_limit {
                parent.spawn(latency::row(owner, &i18n));
            }
        })),
    )
}

pub(crate) fn load(
    panes: Query<(Entity, &MixingPane), Added<MixingPane>>,
    cache: Res<PlayerStateCache>,
    mut commands: Commands,
) {
    for (owner, pane) in &panes {
        let zone_id = pane.zone_id.clone();
        let baseline = cache.audio_inputs_version(&zone_id);
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let result = ivk.get_zone_audio_inputs(GetZoneAudioInputsInvoke { zone_id }).await;
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| finish(world, owner, baseline, true, result));
            Ok(queue)
        }));
    }
}

fn finish(
    world: &mut World,
    owner: Entity,
    baseline: Option<(Uuid, u64)>,
    read: bool,
    result: anyhow::Result<ZoneAudioInputs>,
) {
    let Some(mut pane) = world.get_mut::<MixingPane>(owner) else {
        return;
    };
    pane.busy = false;
    pane.preview = None;
    let zone_id = pane.zone_id.clone();
    drop(pane);
    match result {
        Ok(snapshot) if zone_id == snapshot.zone_id => {
            let mut cache = world.resource_mut::<PlayerStateCache>();
            if read {
                cache.apply_audio_inputs_read(snapshot, baseline);
            } else if cache.audio_inputs_version(&snapshot.zone_id) == baseline
                || cache
                    .audio_inputs_version(&snapshot.zone_id)
                    .is_some_and(|(instance, _)| instance == snapshot.instance_id)
            {
                // Revisions order acknowledged writes; a different actor instance invalidates a late response.
                cache.apply_audio_inputs(snapshot);
            }
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(%error, "zone mixing settings request failed");
            world.trigger(WarningEvent {
                i18n_key: "settings-audio-mixing-failed".into(),
                args: default(),
            });
        }
    }
}

fn save(world: &mut World, owner: Entity, percent: Option<u8>, limit: Option<ZoneLatencyLimit>) {
    let Some(pane) = world.get::<MixingPane>(owner) else {
        return;
    };
    if pane.busy {
        return;
    }
    let zone_id = pane.zone_id.clone();
    let cache = world.resource::<PlayerStateCache>();
    let Some(inputs) = cache.zone_audio_inputs(&zone_id) else {
        return;
    };
    let settings = ZoneMixingSettings {
        background_percent: percent.unwrap_or(inputs.mixing.background_percent),
        latency_limit: limit.unwrap_or(inputs.mixing.latency_limit),
    };
    if settings == inputs.mixing {
        return;
    }
    let baseline = cache.audio_inputs_version(&zone_id);
    let Some(mut pane) = world.get_mut::<MixingPane>(owner) else {
        return;
    };
    pane.busy = true;
    pane.preview = None;
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.set_zone_mixing(SetZoneMixingInvoke { zone_id, settings }).await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| finish(world, owner, baseline, false, result));
        Ok(queue)
    }));
}

fn on_percent(
    event: On<ValueChange<f32>>,
    controls: Query<&BackgroundSlider>,
    mut panes: Query<&mut MixingPane>,
    mut commands: Commands,
) {
    let Ok(control) = controls.get(event.event_target()) else {
        return;
    };
    let owner = control.0;
    let Ok(mut pane) = panes.get_mut(owner) else {
        return;
    };
    if pane.busy {
        return;
    }
    let percent = event.value.clamp(0.0, 100.0).round() as u8;
    if pane.preview != Some(percent) {
        pane.preview = Some(percent);
    }
    if event.is_final {
        pane.preview = None;
        commands.queue(move |world: &mut World| save(world, owner, Some(percent), None));
    }
}

fn on_cancel(event: On<PointerCancel>, controls: Query<&BackgroundSlider>, mut panes: Query<&mut MixingPane>) {
    let Ok(control) = controls.get(event.entity) else {
        return;
    };
    if let Ok(mut pane) = panes.get_mut(control.0) {
        if pane.preview.is_some() {
            pane.preview = None;
        }
    }
}

pub(crate) fn sync(
    panes: Query<&MixingPane>,
    cache: Res<PlayerStateCache>,
    mut commands: Commands,
    sliders: Query<(Entity, &BackgroundSlider, &SliderValue, Has<InteractionDisabled>)>,
    mut labels: Query<&mut Text>,
) {
    for (entity, control, value, disabled) in &sliders {
        let Ok(pane) = panes.get(control.0) else {
            continue;
        };
        let inputs = cache.zone_audio_inputs(&pane.zone_id);
        let percent = pane
            .preview
            .or_else(|| inputs.map(|inputs| inputs.mixing.background_percent))
            .unwrap_or(25) as f32;
        if value.0 != percent {
            commands.entity(entity).insert(SliderValue(percent));
        }
        if let Ok(mut label) = labels.get_mut(control.1)
            && label.0.strip_suffix('%').and_then(|value| value.parse::<u8>().ok()) != Some(percent as u8)
        {
            label.0 = format!("{percent:.0}%");
        }
        set_disabled(&mut commands, entity, disabled, pane.busy || inputs.is_none());
    }
}

fn set_disabled(commands: &mut Commands, entity: Entity, actual: bool, desired: bool) {
    if actual == desired {
        return;
    }
    if desired {
        commands.entity(entity).insert(InteractionDisabled);
    } else {
        commands.entity(entity).remove::<InteractionDisabled>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{
        color::ColorToPacked,
        input_focus::{FocusCause, InputFocus},
        text::TextCursorStyle,
    };
    use bevy_flair::prelude::Styled;

    // Real Flair styles and editor/slider controls, using a synthetic viewport.
    #[test]
    fn zone_mixing_uses_the_owning_surface_colors() {
        let mut app = crate::router_setup::test_support::normal_ui_layout_app_with_native_widgets();
        let world = app.world_mut();
        let stylesheet = crate::ui::view::player::stylesheet(world);
        let camera = world.query_filtered::<Entity, With<Camera2d>>().single(world).unwrap();
        let ordinary = ui_widget::UiTheme::from_id(ui_widget::ThemeId::LightFlat);
        let mut scopes = Vec::new();
        for cover in [false, true] {
            let mut style = crate::ui::layout::ordinary_theme_style(&ordinary);
            style.set("--player-unit", "1px");
            if cover {
                style.set("--ly-paper", "#272018");
                style.set("--ly-ink", "#f4ede4");
                style.set("--ly-accent", "#e3a96c");
                style.set("--ly-input", "#3b3025");
            }
            let root = world
                .spawn((
                    Node {
                        width: px(420),
                        ..default()
                    },
                    ClassList::new("player"),
                    Styled::new(stylesheet.clone()),
                    style,
                    UiTargetCamera(camera),
                ))
                .id();
            let mixing = world
                .spawn((ChildOf(root), panel("room".into(), crate::i18n::build_i18n("en"))))
                .id();
            scopes.push(mixing);
        }
        let cover = scopes[1];
        let mut children = world.query::<&Children>();
        let descendants = children.query(world).iter_descendants(cover).collect::<Vec<_>>();
        let field = descendants
            .iter()
            .copied()
            .find(|entity| world.get::<latency::LatencyField>(*entity).is_some())
            .unwrap();
        world.resource_mut::<InputFocus>().set(field, FocusCause::Navigated);
        for entity in world
            .query_filtered::<Entity, With<BackgroundSlider>>()
            .iter(world)
            .collect::<Vec<_>>()
        {
            world.entity_mut(entity).remove::<InteractionDisabled>();
        }

        app.finish();
        app.cleanup();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !app
            .world()
            .resource::<AssetServer>()
            .is_loaded_with_dependencies(stylesheet.id())
        {
            assert!(std::time::Instant::now() < deadline, "player stylesheet must load");
            app.update();
            std::thread::yield_now();
        }
        app.update();
        app.update();

        let world = app.world();
        let mut fill = |scope| {
            children
                .query(world)
                .iter_descendants(scope)
                .find(|entity| {
                    world
                        .get::<ClassList>(*entity)
                        .is_some_and(|classes| classes.contains("slider-fill"))
                })
                .unwrap()
        };
        let background = |entity| world.get::<BackgroundColor>(entity).unwrap().0.to_srgba().to_u8_array();
        let accent = Color::srgb_u8(0xe3, 0xa9, 0x6c).to_srgba().to_u8_array();
        assert_eq!(background(fill(cover)), accent);
        assert_eq!(
            background(fill(scopes[0])),
            ordinary
                .color(&ui_widget::tokens::BUTTON_PRIMARY_BG)
                .to_srgba()
                .to_u8_array()
        );
        let surface = descendants
            .iter()
            .copied()
            .find(|entity| {
                world
                    .get::<ClassList>(*entity)
                    .is_some_and(|classes| classes.contains("zone-mixing-row"))
            })
            .unwrap();
        assert_eq!(background(surface), [0x27, 0x20, 0x18, 255]);
        assert_eq!(background(field), [0x3b, 0x30, 0x25, 255]);
        let outline = world.get::<Outline>(field).unwrap();
        assert_eq!(outline.width, px(2));
        assert_eq!(outline.color.to_srgba().to_u8_array(), accent);
        assert_eq!(
            world
                .get::<TextCursorStyle>(field)
                .unwrap()
                .color
                .to_srgba()
                .to_u8_array(),
            [0xf4, 0xed, 0xe4, 255]
        );
    }
}

//! Selected Zone volume uses the same transient request owner as the old bar.
use super::*;
use crate::ui::{volume::gain_to_percent, widget::zone_volume::ZoneVolumeRequests};
use bevy::{
    input_focus::InputFocusVisible,
    ui::InteractionDisabled,
    ui_widgets::{RequestClose, SliderDragState, popover::PopoverAlign},
};
use bevy_flair::prelude::*;
use lianyin_share::structs::{invoke::PlaybackAuthorityGuard, permission::Permissions};
use ui_widget::{
    TapActivate,
    design_system::{self as ds, ButtonKind, SliderOptions},
};

#[derive(Component)]
struct VolumePanel;
#[derive(Component, Default, Clone)]
struct Volume;
/// The first pointer preview binds this interaction, including unavailable authority.
#[derive(Component)]
struct VolumeGesture(Option<PlaybackAuthorityGuard>);
#[derive(Component, Default, Clone)]
struct Mute;
#[derive(Component, Default, Clone)]
struct Number(Option<u8>);
#[derive(Resource, Default)]
struct LastAudible(std::collections::HashMap<lianyin_share::structs::zone_control::ZoneTarget, f32>);

pub(super) fn install(app: &mut App) {
    app.init_resource::<LastAudible>()
        .add_observer(open)
        .add_observer(adjust)
        .add_observer(end_adjust)
        .add_observer(mute)
        .add_observer(change_volume)
        .add_systems(Update, sync);
}
fn open(event: On<chrome::PanelRequested>, focus: Res<InputFocusVisible>, mut commands: Commands) {
    if event.action != chrome::Action::Volume {
        return;
    }
    let opener = event.opener;
    let keyboard = focus.0;
    commands.queue(move |world: &mut World| {
        if let Some(top) = world.resource::<ds::OpenOverlays>().top() {
            let same = world.get::<VolumePanel>(top).is_some();
            world.trigger(RequestClose { source: top });
            if same { return; }
        }
        let i18n = world.resource::<I18n>().clone();
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        let placement = ds::AnchoredPlacement { align: PopoverAlign::End, prefer_above: true, gap: 12.0, ..default() };
        match world.spawn_scene(ds::popover(i18n.t("player-volume"), opener, placement, keyboard, bsn_list! {
            @ds::icon_button(i18n.t("player-toggle-mute"), bsn_list!{@ds::svg_icon(icons.volume_2())}, ButtonKind::Ghost) Mute Name::new("player-volume-mute")
            -- @ds::slider_with_options(0.0, 0.0, 100.0, SliderOptions { label: i18n.t("player-volume"), step: 1.0, precision: 0 }) Volume Name::new("player-volume-slider")
            -- Text::default() Number::default() Name::new("player-volume-number") ClassList::new("zone-volume-number")
        })) {
            Ok(mut panel) => { panel.insert((VolumePanel, ds::PopoverOnClose(cancel_input), ChildOf(opener), ClassList::new("ly-popover player-volume-panel"), Name::new("player-volume-panel"))); }
            Err(error) => error!(?error, "could not mount volume panel"),
        }
    });
}
fn cancel_input(world: &mut World, panel: Entity) {
    let mut children = world.query::<&Children>();
    let children = children.query(world);
    let sliders = children
        .iter_descendants(panel)
        .filter(|entity| world.get::<Volume>(*entity).is_some())
        .collect::<Vec<_>>();
    for slider in sliders {
        world.resource_mut::<ZoneVolumeRequests>().cancel_source(slider);
        ds::cancel_slider_interaction(world, slider);
        world.entity_mut(slider).remove::<VolumeGesture>();
    }
}
fn adjust(
    event: On<ValueChange<f32>>,
    sliders: Query<Option<&VolumeGesture>, With<Volume>>,
    cache: Res<PlayerStateCache>,
    mut requests: ResMut<ZoneVolumeRequests>,
    mut commands: Commands,
) {
    let Ok(gesture) = sliders.get(event.source) else {
        return;
    };
    if !event.value.is_finite() {
        return;
    }
    let current = cache.current_playback_guard();
    let allowed = cache.current_action_allowed(Permissions::ZONE_VOLUME);
    // Native pointer input starts with a preview. Keyboard steps are final
    // events and capture the authority at that individual activation instead.
    if !event.is_final && gesture.is_none() {
        commands
            .entity(event.source)
            .insert(VolumeGesture(current.clone().filter(|_| allowed)));
    }
    let guard = gesture.map_or(current.as_ref(), |gesture| gesture.0.as_ref());
    if !allowed || guard.is_none() || guard != current.as_ref() {
        if gesture.is_some() {
            commands.entity(event.source).insert(VolumeGesture(None));
        }
        return;
    }
    if let Some(guard) = guard {
        requests.submit_selected(guard.clone(), event.value, event.is_final, event.source);
    }
}
fn end_adjust(event: On<ds::SliderInteractionEnd>, sliders: Query<(), With<Volume>>, mut commands: Commands) {
    if sliders.contains(event.entity) {
        commands.entity(event.entity).remove::<VolumeGesture>();
    }
}
#[derive(Event)]
pub(super) struct ChangeVolume {
    pub source: Entity,
    /// None toggles mute using the selected Zone's last audible value.
    pub step: Option<f32>,
}

fn mute(event: On<TapActivate>, buttons: Query<(), With<Mute>>, mut commands: Commands) {
    if buttons.contains(event.entity) {
        commands.trigger(ChangeVolume {
            source: event.entity,
            step: None,
        });
    }
}

fn change_volume(
    event: On<ChangeVolume>,
    cache: Res<PlayerStateCache>,
    mut requests: ResMut<ZoneVolumeRequests>,
    mut remembered: ResMut<LastAudible>,
) {
    if !cache.current_action_allowed(Permissions::ZONE_VOLUME) {
        return;
    }
    let Some(guard) = cache.current_playback_guard() else {
        return;
    };
    let current = value(&cache, &requests);
    let next = match event.step {
        Some(delta) => (current + delta).clamp(0.0, 100.0),
        None if current > 0.0 => {
            remembered.0.insert(guard.target.clone(), current);
            0.0
        }
        None => remembered.0.get(&guard.target).copied().unwrap_or(50.0),
    };
    requests.submit_selected(guard, next, true, event.source);
}
fn value(cache: &PlayerStateCache, requests: &ZoneVolumeRequests) -> f32 {
    requests
        .selected_preview(cache)
        .unwrap_or_else(|| gain_to_percent(cache.effective_current_state().and_then(|s| s.volume).unwrap_or(0.0)))
}
fn sync(
    cache: Res<PlayerStateCache>,
    requests: Res<ZoneVolumeRequests>,
    mut remembered: ResMut<LastAudible>,
    mut sliders: Query<(Entity, &SliderValue, Option<&SliderDragState>, Has<InteractionDisabled>), With<Volume>>,
    mut buttons: Query<(Entity, Has<InteractionDisabled>), With<Mute>>,
    mut numbers: Query<(&mut Text, &mut Number)>,
    mut commands: Commands,
) {
    if sliders.is_empty() && buttons.is_empty() && numbers.is_empty() {
        return;
    }
    let current = value(&cache, &requests);
    if current > 0.0
        && let Some(target) = cache.effective_current_target()
        && remembered.0.get(target) != Some(&current)
    {
        remembered.0.insert(target.clone(), current);
    }
    let disabled = !cache.current_action_allowed(Permissions::ZONE_VOLUME);
    for (entity, value, drag, was_disabled) in &mut sliders {
        if !drag.is_some_and(|d| d.dragging) && value.0 != current {
            commands.entity(entity).insert(SliderValue(current));
        }
        if was_disabled != disabled {
            if disabled {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
    for (entity, was_disabled) in &mut buttons {
        if was_disabled != disabled {
            if disabled {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
    let percent = current.round() as u8;
    for (mut text, mut number) in &mut numbers {
        if number.0 != Some(percent) {
            number.0 = Some(percent);
            text.0 = format!("{percent}%");
        }
    }
}

//! Favorite action for the fixed catalog identity shown by the detail view.
use super::*;
use crate::{i18n::I18n, plugin::svg_icon::ResSvgIcons, ui::ui_event::MusiclistChangedEvent};
use bevy::{a11y::AccessibilityNode, ui::InteractionDisabled, ui_widgets::observe};
use lianyin_share::structs::invoke::{
    GetMusicLikeStateInvoke, GetMusicLikeStateReturn, MusicLikeState, MusicLikeUnavailableReason, SetMusicLikedInvoke,
    SetMusicLikedReturn,
};

#[derive(Component, Default)]
struct TrackLike {
    target: Option<GetMusicLikeStateInvoke>,
    confirmed: Option<MusicLikeState>,
    busy: bool,
    changed: bool,
}

pub(super) fn install(app: &mut App) {
    app.add_observer(on_likes_changed);
}

pub(super) fn button(i18n: &I18n, icons: &crate::plugin::svg_icon::SvgIconsArc) -> impl Bundle {
    let label = i18n.t("player-like");
    let mut accessibility = accesskit::Node::new(accesskit::Role::Button);
    accessibility.set_label(label.clone());
    (
        ds::labelled_button(label, ds::ButtonKind::Ghost, Some(icons.heart())),
        AccessibilityNode(accessibility),
        TrackLike::default(),
        InteractionDisabled,
        observe(toggle),
    )
}

pub(super) fn bind(world: &mut World, button: Entity, id: &MusicId, meta: &MusicMeta) {
    let Some(mut like) = world.get_mut::<TrackLike>(button) else {
        return;
    };
    let target = GetMusicLikeStateInvoke {
        music_id: id.clone(),
        selection: meta.selection.clone(),
    };
    if like.target.as_ref() == Some(&target) || *id == MusicId::default() {
        return;
    }
    like.target = Some(target);
    like.confirmed = None;
    like.busy = false;
    like.changed = false;
    read(world, button);
}

fn read(world: &mut World, button: Entity) {
    let Some(mut like) = world.get_mut::<TrackLike>(button) else {
        return;
    };
    let Some(id) = like.target.clone() else { return };
    if like.busy {
        like.changed = true;
        return;
    }
    like.busy = true;
    world.entity_mut(button).insert(InteractionDisabled);
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let current = ivk.get_music_like_state(id.clone()).await;
        let result = match current {
            Ok(GetMusicLikeStateReturn::Available(value)) => Some(value),
            _ => None,
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish(world, button, id, result, Completion::Read));
        Ok(cq)
    }));
}

fn toggle(event: On<TapActivate>, mut likes: Query<&mut TrackLike>, mut commands: Commands) {
    let button = event.entity;
    let Ok(mut like) = likes.get_mut(button) else { return };
    let Some((id, selection, liked)) = like
        .confirmed
        .as_ref()
        .zip(like.target.as_ref())
        .map(|(state, id)| (id.clone(), state.selection.clone(), !state.is_liked))
    else {
        return;
    };
    if like.busy {
        return;
    }
    like.busy = true;
    commands.entity(button).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_music_liked(SetMusicLikedInvoke {
                selection,
                music_id: id.music_id.clone(),
                is_liked: liked,
            })
            .await;
        let (result, completion) = match result {
            Ok(SetMusicLikedReturn::Applied { state, .. }) => (Some(state), Completion::Write),
            Ok(SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::SelectionChanged)) => {
                (None, Completion::SelectionChanged)
            }
            _ => (None, Completion::Write),
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish(world, button, id, result, completion));
        Ok(cq)
    }));
}

enum Completion {
    Read,
    Write,
    SelectionChanged,
}

fn finish(
    world: &mut World,
    button: Entity,
    id: GetMusicLikeStateInvoke,
    result: Option<MusicLikeState>,
    completion: Completion,
) {
    let Some(mut like) = world
        .get_mut::<TrackLike>(button)
        .filter(|like| like.target.as_ref() == Some(&id))
    else {
        return;
    };
    let failed = !matches!(completion, Completion::Read) && result.is_none();
    if result.is_some() || !failed {
        like.confirmed = result;
    }
    like.busy = false;
    let changed = std::mem::take(&mut like.changed) || matches!(completion, Completion::SelectionChanged);
    let available = like.confirmed.is_some();
    let liked = like.confirmed.as_ref().is_some_and(|state| state.is_liked);
    let i18n = world.resource::<I18n>();
    let description = i18n.t(if liked { "player-unlike" } else { "player-like" });
    let failure = failed.then(|| i18n.t("player-like-failed"));
    let icon = &world.resource::<ResSvgIcons>().icons;
    let icon = if liked { icon.heart_filled() } else { icon.heart() };
    let children = world
        .get::<Children>(button)
        .map(|children| children.to_vec())
        .unwrap_or_default();
    for child in children {
        if world.get::<bevy_resvg::prelude::UiSvg>(child).is_some() {
            world.entity_mut(child).insert(icon.clone());
        }
    }
    if let Some(mut node) = world.get_mut::<AccessibilityNode>(button) {
        node.set_label(description);
        node.set_toggled(if liked {
            accesskit::Toggled::True
        } else {
            accesskit::Toggled::False
        });
    }
    if let Some(mut style) = world.get_mut::<bevy_flair::prelude::ClassList>(button)
        && style.contains("soft") != liked
    {
        if liked {
            style.remove("ghost");
            style.add("soft");
        } else {
            style.remove("soft");
            style.add("ghost");
        }
    }
    if let Some(failure) = failure {
        world.trigger(ui_widget::ShowToast::warning(failure));
    }
    if changed {
        read(world, button);
    } else if available {
        world.entity_mut(button).remove::<InteractionDisabled>();
    }
}

fn on_likes_changed(event: On<MusiclistChangedEvent>, likes: Query<(Entity, &TrackLike)>, mut commands: Commands) {
    for (button, like) in &likes {
        if like
            .confirmed
            .as_ref()
            .is_some_and(|state| state.musiclist_id == event.0.musiclist_id)
        {
            commands.queue(move |world: &mut World| read(world, button));
        }
    }
}

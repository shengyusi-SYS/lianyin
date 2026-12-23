use accesskit::Role;
use bevy::{
    a11y::AccessibilityNode,
    ecs::{system::SystemParam, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
    window::SystemCursorIcon,
};
use lianyin_share::structs::{
    emit::MusiclistChangeKind,
    invoke::{
        GetMusicLikeStateInvoke, GetMusicLikeStateReturn, InvokeSenderTrait, MusicLikeUnavailableReason,
        SetMusicLikedInvoke, SetMusicLikedReturn,
    },
};
use ui_widget::{
    TapActivate,
    controls::{Tooltip, toast::ShowToast},
    cursor::EntityCursor,
};

use crate::{
    i18n::I18n,
    plugin::AsyncTask,
    ui::{playback_projection::current_zone::CurrentZonePlaybackProjection, ui_event::MusiclistChangedEvent},
};

#[derive(Component, Default, Clone)]
pub(crate) struct CurrentMusicLikeButton;

#[derive(Component, Default, Clone)]
pub(crate) struct CurrentMusicLikeIconOutline;

#[derive(Component, Default, Clone)]
pub(crate) struct CurrentMusicLikeIconFilled;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum PlayerMusicLikePhase {
    #[default]
    Neutral,
    Loading,
    Ready,
    Mutating,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QueryGuard {
    selection: Option<lianyin_share::structs::music::TrackSelection>,
    music_id: String,
    track_epoch: u64,
    token: u64,
    retry_on_stale: bool,
    identity_requery: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MutationGuard {
    selection: Option<lianyin_share::structs::music::TrackSelection>,
    music_id: String,
    track_epoch: u64,
    token: u64,
    desired_is_liked: bool,
    resolved_music_id: Option<String>,
    musiclist_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LikeEffect {
    None,
    Query(QueryGuard),
    SelectionChanged(QueryGuard),
    Warning,
}

#[derive(Resource, Debug, Default)]
pub(crate) struct PlayerMusicLikeState {
    // Playback owns the original member. Only the action uses the group
    // confirmed by the last accepted Favorites read or write.
    action_selection: Option<lianyin_share::structs::music::TrackSelection>,
    selection: Option<lianyin_share::structs::music::TrackSelection>,
    requested_music_id: Option<String>,
    resolved_music_id: Option<String>,
    track_epoch: u64,
    next_token: u64,
    query_in_flight: Option<u64>,
    mutation_in_flight: Option<u64>,
    musiclist_id: Option<String>,
    revision_floor: u64,
    confirmed_by_mutation_revision: Option<u64>,
    confirmed: Option<bool>,
    phase: PlayerMusicLikePhase,
    identity_requery_in_flight: Option<u64>,
}

pub(crate) fn sync_player_music_like(
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    mut state: ResMut<PlayerMusicLikeState>,
    ui: LikeButtonUi,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    if ui.buttons.is_empty() {
        if state.requested_music_id.is_some() {
            state.exit_page();
        }
        return;
    }

    let snapshot = projection.as_deref().and_then(CurrentZonePlaybackProjection::snapshot);
    let show_button = snapshot.is_none_or(crate::playback_display::uses_song_metadata);
    let display = if show_button { Display::Flex } else { Display::None };
    for (button, ..) in &ui.buttons {
        if let Ok((Some(node), ..)) = ui.hierarchy.get(button)
            && node.display != display
        {
            let mut node = node.clone();
            node.display = display;
            commands.entity(button).insert(node);
        }
    }
    if !show_button {
        if state.requested_music_id.is_some() {
            state.exit_page();
        }
        return;
    }

    if !ui.buttons.iter().any(|(button, ..)| ui.visible(button)) {
        return;
    }
    let music_id = snapshot
        .and_then(|state| state.music_id.as_ref())
        .map(|music_id| music_id.as_str());
    let selection = music_id.and_then(|_| snapshot?.track_selection.as_ref());
    let changed = state.requested_music_id.as_deref() != music_id
        || state.selection.as_ref().map(|s| s.member_id) != selection.map(|s| s.member_id);
    let query = if changed {
        state.begin_selection(music_id.map(str::to_owned), selection.cloned())
    } else {
        None
    };
    ui.project(&state, &i18n, &mut commands);
    if let Some(guard) = query {
        commands.trigger(query_task(guard));
    }
}

pub(crate) fn on_player_music_like_activate(
    event: On<TapActivate>,
    buttons: Query<(), With<CurrentMusicLikeButton>>,
    mut state: ResMut<PlayerMusicLikeState>,
    mut commands: Commands,
    i18n: Res<I18n>,
) {
    if !buttons.contains(event.entity) {
        return;
    }
    let Some(guard) = state.begin_mutation() else {
        return;
    };
    commands
        .entity(event.entity)
        .insert((InteractionDisabled, EntityCursor::System(SystemCursorIcon::NotAllowed)));
    commands.trigger(mutation_task(guard, i18n.clone()));
}

pub(crate) fn on_positions_changed_for_player_like(
    event: On<crate::ui::ui_event::CatalogPositionsChanged>,
    mut state: ResMut<PlayerMusicLikeState>,
    mut commands: Commands,
) {
    if event.0.iter().any(|id| {
        Some(id.as_str()) == state.requested_music_id.as_deref()
            || Some(id.as_str()) == state.resolved_music_id.as_deref()
    }) {
        let id = state.requested_music_id.clone();
        let selected = state.selection.clone();
        state.exit_page();
        if let Some(guard) = state.begin_selection(id, selected) {
            commands.trigger(query_task(guard));
        }
    }
}

pub(crate) fn on_musiclist_changed_for_player_like(
    event: On<MusiclistChangedEvent>,
    mut state: ResMut<PlayerMusicLikeState>,
    mut commands: Commands,
) {
    if event.0.kind != MusiclistChangeKind::Updated {
        return;
    }
    let revision = event
        .0
        .musiclist
        .as_ref()
        .map(|musiclist| musiclist.music_list.baseline_revision)
        .unwrap_or_else(|| state.revision_floor.saturating_add(1));
    if let LikeEffect::Query(guard) = state.observe_musiclist_updated(&event.0.musiclist_id, revision) {
        commands.trigger(query_task(guard));
    }
}

fn has_like_controls(world: &mut World) -> bool {
    world
        .query_filtered::<Entity, With<CurrentMusicLikeButton>>()
        .iter(world)
        .next()
        .is_some()
}

fn query_task(guard: QueryGuard) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = match guard.music_id.as_str().try_into() {
            Ok(music_id) => {
                ivk.get_music_like_state(GetMusicLikeStateInvoke {
                    selection: guard.selection.clone(),
                    music_id,
                })
                .await
            }
            Err(error) => {
                tracing::warn!(%error, "player like query received an invalid local music id");
                return Ok(CommandQueue::default());
            }
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if !has_like_controls(world) {
                return;
            }
            let effect = world
                .resource_mut::<PlayerMusicLikeState>()
                .apply_query(&guard, result.map_err(|_| ()));
            apply_effect(world, effect, None);
            render_like_button(world);
        });
        Ok(queue)
    })
}

fn mutation_task(guard: MutationGuard, i18n: I18n) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = match guard.music_id.as_str().try_into() {
            Ok(music_id) => {
                ivk.set_music_liked(SetMusicLikedInvoke {
                    selection: guard.selection.clone(),
                    music_id,
                    is_liked: guard.desired_is_liked,
                })
                .await
            }
            Err(error) => {
                tracing::warn!(%error, "player like mutation received an invalid local music id");
                return Ok(CommandQueue::default());
            }
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if !has_like_controls(world) {
                return;
            }
            let effect = world
                .resource_mut::<PlayerMusicLikeState>()
                .apply_mutation(&guard, result.map_err(|_| ()));
            apply_effect(world, effect, Some(&i18n));
            render_like_button(world);
        });
        Ok(queue)
    })
}

fn apply_effect(world: &mut World, effect: LikeEffect, i18n: Option<&I18n>) {
    match effect {
        LikeEffect::None => {}
        LikeEffect::Query(guard) => world.commands().trigger(query_task(guard)),
        LikeEffect::Warning | LikeEffect::SelectionChanged(_) => {
            if let LikeEffect::SelectionChanged(guard) = effect {
                world.commands().trigger(query_task(guard));
            }
            let message = i18n
                .map(|i18n| i18n.t("player-like-failed"))
                .unwrap_or_else(|| "Failed to update like state".to_string());
            world.commands().trigger(ShowToast::warning(message).duration_ms(5000));
        }
    }
}

#[derive(Component)]
struct LikeButtonProjection {
    key: &'static str,
    confirmed: Option<bool>,
    disabled: bool,
    language_tick: u32,
    children_tick: Option<u32>,
    label: String,
}

#[derive(SystemParam)]
pub(crate) struct LikeButtonUi<'w, 's> {
    buttons: Query<
        'w,
        's,
        (
            Entity,
            Option<&'static LikeButtonProjection>,
            Option<&'static Tooltip>,
            Option<&'static AccessibilityNode>,
            Has<InteractionDisabled>,
            Option<&'static EntityCursor>,
            Option<Ref<'static, Children>>,
        ),
        With<CurrentMusicLikeButton>,
    >,
    hierarchy: Query<
        'w,
        's,
        (
            Option<&'static Node>,
            Option<&'static Visibility>,
            Option<&'static ChildOf>,
        ),
    >,
    icons: Query<
        'w,
        's,
        (
            Has<CurrentMusicLikeIconFilled>,
            Has<CurrentMusicLikeIconOutline>,
            Option<&'static Visibility>,
        ),
        Or<(With<CurrentMusicLikeIconFilled>, With<CurrentMusicLikeIconOutline>)>,
    >,
}

impl LikeButtonUi<'_, '_> {
    fn visible(&self, mut entity: Entity) -> bool {
        while let Ok((node, visibility, parent)) = self.hierarchy.get(entity) {
            if node.is_some_and(|node| node.display == Display::None) || visibility == Some(&Visibility::Hidden) {
                return false;
            }
            let Some(parent) = parent else { break };
            entity = parent.parent();
        }
        true
    }

    fn project(&self, state: &PlayerMusicLikeState, i18n: &Res<I18n>, commands: &mut Commands) {
        let (phase, confirmed) = (state.phase, state.confirmed);
        let key = match (phase, confirmed) {
            (PlayerMusicLikePhase::Ready, Some(true)) => "player-unlike",
            (PlayerMusicLikePhase::Ready, Some(false)) => "player-like",
            (PlayerMusicLikePhase::Unavailable, _) | (PlayerMusicLikePhase::Neutral, _) => "player-like-unavailable",
            _ => "player-like-loading",
        };
        let disabled = state.mutation_in_flight.is_some() || phase != PlayerMusicLikePhase::Ready;
        let language_tick = i18n.last_changed().get();
        let cursor = EntityCursor::System(if disabled {
            SystemCursorIcon::NotAllowed
        } else {
            SystemCursorIcon::Pointer
        });
        let mut label = None;
        for (button, cached, tooltip, accessibility, was_disabled, old_cursor, children) in &self.buttons {
            if !self.visible(button) {
                continue;
            }
            let children_tick = children.as_ref().map(|children| children.last_changed().get());
            let icons_match = children.as_ref().is_none_or(|children| {
                children.iter().all(|child| {
                    self.icons.get(child).map_or(true, |(filled, _, visibility)| {
                        visibility == Some(&icon_visibility(filled, confirmed))
                    })
                })
            });
            let matches = cached.is_some_and(|cached| {
                cached.key == key
                    && cached.confirmed == confirmed
                    && cached.disabled == disabled
                    && cached.language_tick == language_tick
                    && cached.children_tick == children_tick
                    && tooltip.is_some_and(|tooltip| tooltip.text == cached.label)
                    && accessibility.is_some_and(|node| {
                        node.0.label() == Some(cached.label.as_str()) && node.0.is_disabled() == disabled
                    })
                    && was_disabled == disabled
                    && old_cursor == Some(&cursor)
                    && icons_match
            });
            if matches {
                continue;
            }
            let label = label.get_or_insert_with(|| i18n.t(key));
            let mut entity = commands.entity(button);
            entity.insert(LikeButtonProjection {
                key,
                confirmed,
                disabled,
                language_tick,
                children_tick,
                label: label.clone(),
            });
            if tooltip.is_none_or(|tooltip| tooltip.text != *label) {
                entity.insert(Tooltip::new(label.clone()));
            }
            if accessibility
                .is_none_or(|node| node.0.label() != Some(label.as_str()) || node.0.is_disabled() != disabled)
            {
                let mut node = accessibility
                    .map(|node| node.0.clone())
                    .unwrap_or_else(|| accesskit::Node::new(Role::Button));
                node.set_label(label.clone());
                if disabled {
                    node.set_disabled();
                } else {
                    node.clear_disabled();
                }
                entity.insert(AccessibilityNode(node));
            }
            if was_disabled != disabled {
                if disabled {
                    entity.insert(InteractionDisabled);
                } else {
                    entity.remove::<InteractionDisabled>();
                }
            }
            if old_cursor != Some(&cursor) {
                entity.insert(cursor.clone());
            }
            if let Some(children) = children {
                for child in children.iter() {
                    let Ok((filled, _, current)) = self.icons.get(child) else {
                        continue;
                    };
                    let next = icon_visibility(filled, confirmed);
                    if current != Some(&next) {
                        commands.entity(child).insert(next);
                    }
                }
            }
        }
    }
}

fn icon_visibility(filled: bool, confirmed: Option<bool>) -> Visibility {
    if filled == (confirmed == Some(true)) {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

fn render_like_button_system(
    state: Res<PlayerMusicLikeState>,
    ui: LikeButtonUi,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    ui.project(&state, &i18n, &mut commands);
}

fn render_like_button(world: &mut World) {
    world
        .run_system_cached(render_like_button_system)
        .expect("like state and localization are installed before projection");
}

impl PlayerMusicLikeState {
    #[cfg(test)]
    fn begin_track(&mut self, music_id: Option<String>) -> Option<QueryGuard> {
        self.begin_selection(music_id, None)
    }
    fn begin_selection(
        &mut self,
        music_id: Option<String>,
        selection: Option<lianyin_share::structs::music::TrackSelection>,
    ) -> Option<QueryGuard> {
        if self.requested_music_id == music_id && self.selection == selection {
            return None;
        }
        self.track_epoch = self.track_epoch.wrapping_add(1);
        self.requested_music_id = music_id;
        self.selection = selection;
        self.action_selection = None;
        self.resolved_music_id = None;
        self.query_in_flight = None;
        self.mutation_in_flight = None;
        self.musiclist_id = None;
        self.revision_floor = 0;
        self.confirmed_by_mutation_revision = None;
        self.confirmed = None;
        self.identity_requery_in_flight = None;
        self.phase = if self.requested_music_id.is_some() {
            PlayerMusicLikePhase::Loading
        } else {
            PlayerMusicLikePhase::Neutral
        };
        self.start_query(true, false)
    }

    fn allocate_token(&mut self) -> u64 {
        self.next_token = self.next_token.wrapping_add(1);
        self.next_token
    }

    fn start_query(&mut self, retry_on_stale: bool, identity_requery: bool) -> Option<QueryGuard> {
        let music_id = self.requested_music_id.clone()?;
        let token = self.allocate_token();
        self.query_in_flight = Some(token);
        if identity_requery {
            self.identity_requery_in_flight = Some(token);
        }
        if self.mutation_in_flight.is_none() {
            self.phase = PlayerMusicLikePhase::Loading;
        }
        Some(QueryGuard {
            selection: self.selection.clone(),
            music_id,
            track_epoch: self.track_epoch,
            token,
            retry_on_stale,
            identity_requery,
        })
    }

    fn query_current(&mut self) -> Option<QueryGuard> {
        self.start_query(true, false)
    }

    fn finish_query(&mut self, guard: &QueryGuard) {
        if self.query_in_flight == Some(guard.token) {
            self.query_in_flight = None;
        }
        if self.identity_requery_in_flight == Some(guard.token) {
            self.identity_requery_in_flight = None;
        }
    }

    fn settle_after_query_failure(&mut self) {
        self.phase = if self.mutation_in_flight.is_some() {
            PlayerMusicLikePhase::Mutating
        } else if self.confirmed.is_some() {
            PlayerMusicLikePhase::Ready
        } else {
            PlayerMusicLikePhase::Unavailable
        };
    }

    fn apply_query(&mut self, guard: &QueryGuard, result: Result<GetMusicLikeStateReturn, ()>) -> LikeEffect {
        if guard.track_epoch != self.track_epoch
            || self.requested_music_id.as_ref() != Some(&guard.music_id)
            || self.query_in_flight != Some(guard.token)
        {
            return LikeEffect::None;
        }
        let Ok(GetMusicLikeStateReturn::Available(state)) = result else {
            self.finish_query(guard);
            self.settle_after_query_failure();
            return LikeEffect::None;
        };
        if state.requested_music_id.as_str() != guard.music_id {
            self.finish_query(guard);
            self.settle_after_query_failure();
            return LikeEffect::None;
        }
        if self
            .resolved_music_id
            .as_deref()
            .is_some_and(|resolved| resolved != state.resolved_music_id.as_str())
            || self
                .musiclist_id
                .as_deref()
                .is_some_and(|musiclist_id| musiclist_id != state.musiclist_id)
        {
            self.finish_query(guard);
            self.settle_after_query_failure();
            return LikeEffect::None;
        }
        if state.musiclist_revision < self.revision_floor {
            if guard.retry_on_stale {
                self.finish_query(guard);
                return self
                    .start_query(false, guard.identity_requery)
                    .map(LikeEffect::Query)
                    .unwrap_or(LikeEffect::None);
            }
            self.finish_query(guard);
            self.settle_after_query_failure();
            return LikeEffect::None;
        }
        self.resolved_music_id = Some(state.resolved_music_id.to_string());
        self.musiclist_id = Some(state.musiclist_id);
        self.revision_floor = state.musiclist_revision;
        if self
            .confirmed_by_mutation_revision
            .is_none_or(|revision| state.musiclist_revision > revision)
        {
            self.confirmed = Some(state.is_liked);
            self.action_selection = state.selection;
            self.confirmed_by_mutation_revision = None;
        }
        self.finish_query(guard);
        self.phase = if self.mutation_in_flight.is_some() {
            PlayerMusicLikePhase::Mutating
        } else {
            PlayerMusicLikePhase::Ready
        };
        LikeEffect::None
    }

    fn begin_mutation(&mut self) -> Option<MutationGuard> {
        if self.phase != PlayerMusicLikePhase::Ready || self.mutation_in_flight.is_some() {
            return None;
        }
        let music_id = self.requested_music_id.clone()?;
        let desired_is_liked = !self.confirmed?;
        let token = self.allocate_token();
        self.mutation_in_flight = Some(token);
        let guard = MutationGuard {
            selection: self.action_selection.clone(),
            music_id,
            track_epoch: self.track_epoch,
            token,
            desired_is_liked,
            resolved_music_id: self.resolved_music_id.clone(),
            musiclist_id: self.musiclist_id.clone(),
        };
        self.phase = PlayerMusicLikePhase::Mutating;
        Some(guard)
    }

    fn apply_mutation(&mut self, guard: &MutationGuard, result: Result<SetMusicLikedReturn, ()>) -> LikeEffect {
        if guard.track_epoch != self.track_epoch
            || self.requested_music_id.as_ref() != Some(&guard.music_id)
            || self.mutation_in_flight != Some(guard.token)
        {
            return LikeEffect::None;
        }
        if matches!(
            result,
            Ok(SetMusicLikedReturn::Rejected(
                MusicLikeUnavailableReason::SelectionChanged
            ))
        ) {
            self.mutation_in_flight = None;
            self.confirmed_by_mutation_revision = None;
            self.resolved_music_id = None;
            self.confirmed = None;
            return self
                .query_current()
                .map(LikeEffect::SelectionChanged)
                .unwrap_or(LikeEffect::Warning);
        }
        let Ok(SetMusicLikedReturn::Applied { state, .. }) = result else {
            self.mutation_in_flight = None;
            self.phase = if self.query_in_flight.is_some() && self.confirmed.is_none() {
                PlayerMusicLikePhase::Loading
            } else if self.confirmed.is_some() {
                PlayerMusicLikePhase::Ready
            } else {
                PlayerMusicLikePhase::Unavailable
            };
            return LikeEffect::Warning;
        };
        if state.requested_music_id.as_str() != guard.music_id
            || state.is_liked != guard.desired_is_liked
            || guard
                .resolved_music_id
                .as_deref()
                .is_some_and(|resolved| resolved != state.resolved_music_id.as_str())
            || guard
                .musiclist_id
                .as_deref()
                .is_some_and(|musiclist_id| musiclist_id != state.musiclist_id)
        {
            self.mutation_in_flight = None;
            self.phase = if self.confirmed.is_some() {
                PlayerMusicLikePhase::Ready
            } else {
                PlayerMusicLikePhase::Unavailable
            };
            return LikeEffect::Warning;
        }
        if state.musiclist_revision < self.revision_floor {
            self.mutation_in_flight = None;
            return self.query_current().map(LikeEffect::Query).unwrap_or(LikeEffect::None);
        }
        self.resolved_music_id = Some(state.resolved_music_id.to_string());
        self.musiclist_id = Some(state.musiclist_id);
        self.revision_floor = state.musiclist_revision;
        self.action_selection = state.selection;
        self.confirmed_by_mutation_revision = Some(state.musiclist_revision);
        self.confirmed = Some(state.is_liked);
        self.mutation_in_flight = None;
        self.phase = PlayerMusicLikePhase::Ready;
        LikeEffect::None
    }

    fn observe_musiclist_updated(&mut self, musiclist_id: &str, revision: u64) -> LikeEffect {
        if self.requested_music_id.is_none() {
            return LikeEffect::None;
        }
        let absorb_revision = if let Some(known_musiclist_id) = self.musiclist_id.as_deref() {
            if known_musiclist_id != musiclist_id {
                return LikeEffect::None;
            }
            true
        } else if self.identity_requery_in_flight.is_some() {
            return LikeEffect::None;
        } else {
            false
        };
        if absorb_revision {
            self.revision_floor = self.revision_floor.max(revision);
        }
        self.start_query(true, !absorb_revision)
            .map(LikeEffect::Query)
            .unwrap_or(LikeEffect::None)
    }

    fn exit_page(&mut self) {
        self.begin_selection(None, None);
    }
}

#[cfg(test)]
mod tests {
    fn sync_player_music_like(world: &mut bevy::prelude::World) {
        world.run_system_cached(super::sync_player_music_like).unwrap();
    }

    use accesskit::Role;
    use bevy::{
        a11y::AccessibilityNode,
        picking::hover::Hovered,
        prelude::*,
        ui::{InteractionDisabled, Pressed},
        ui_widgets::Button,
    };
    use lianyin_share::structs::invoke::{
        GetMusicLikeStateReturn, Ivk, MusicLikeState, MusicLikeUnavailableReason, SetMusicLikedReturn,
    };
    use ui_widget::{
        TapActivate, ThemeBackgroundColor, ThemeBorderColor, ThemeFontColor,
        controls::{Tooltip, toast::ShowToast},
        cursor::EntityCursor,
        tokens,
    };

    use super::{
        CurrentMusicLikeIconFilled, CurrentMusicLikeIconOutline, LikeEffect, PlayerMusicLikePhase,
        PlayerMusicLikeState, mutation_task, query_task, render_like_button,
    };
    use crate::{i18n::build_i18n, invoke_sender::InvokeSender, plugin::AsyncTask};

    #[derive(Resource, Default)]
    struct ToastMessages(Vec<String>);

    #[derive(Resource, Default)]
    struct CapturedAsyncTasks(Vec<AsyncTask>);

    fn capture_async_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedAsyncTasks>) {
        tasks.0.push(AsyncTask(event.0.take()));
    }

    fn like_task_app(state: PlayerMusicLikeState) -> App {
        let mut app = App::new();
        app.insert_resource(state)
            .insert_resource(build_i18n("en"))
            .init_resource::<ToastMessages>()
            .add_observer(|event: On<ShowToast>, mut messages: ResMut<ToastMessages>| {
                messages.0.push(event.message.clone());
            });
        app.world_mut().spawn((super::CurrentMusicLikeButton, Button));
        app
    }

    fn like_projection_app(state: PlayerMusicLikeState) -> (App, Entity) {
        let mut app = like_task_app(state);
        let button = app
            .world_mut()
            .query_filtered::<Entity, With<super::CurrentMusicLikeButton>>()
            .single(app.world())
            .expect("like button");
        let mut accessibility = accesskit::Node::new(Role::Button);
        accessibility.set_label("seed label");
        accessibility.set_description("preserved description");
        accessibility.set_disabled();
        let outline = app
            .world_mut()
            .spawn((CurrentMusicLikeIconOutline, Visibility::Inherited))
            .id();
        let filled = app
            .world_mut()
            .spawn((CurrentMusicLikeIconFilled, Visibility::Hidden))
            .id();
        app.world_mut().entity_mut(button).insert((
            InteractionDisabled,
            AccessibilityNode(accessibility),
            Tooltip::new("seed tooltip"),
            ThemeFontColor(tokens::TEXT_MUTED),
            ThemeBackgroundColor(tokens::BG_TRANSPARENT),
            ThemeBorderColor(tokens::BG_TRANSPARENT),
            Node {
                min_width: Val::Px(44.0),
                min_height: Val::Px(44.0),
                ..default()
            },
        ));
        app.world_mut().entity_mut(button).add_child(outline);
        app.world_mut().entity_mut(button).add_child(filled);
        (app, button)
    }

    #[test]
    fn like_frame_projection_declares_component_access_without_exclusive_world() {
        use bevy::ecs::system::IntoSystem;
        let mut world = World::new();
        let mut sync = IntoSystem::into_system(super::sync_player_music_like);
        assert!(!sync.initialize(&mut world).is_exclusive());
        let mut render = IntoSystem::into_system(super::render_like_button_system);
        assert!(!render.initialize(&mut world).is_exclusive());
    }

    #[test]
    fn unchanged_song_does_not_dirty_like_state_and_hidden_controls_do_no_visual_work() {
        let (mut app, button) = like_projection_app(PlayerMusicLikeState::default());
        sync_player_music_like(app.world_mut());
        app.world_mut().clear_trackers();
        sync_player_music_like(app.world_mut());
        assert!(
            !app.world()
                .get_resource_ref::<PlayerMusicLikeState>()
                .unwrap()
                .is_changed()
        );
        let root = app
            .world_mut()
            .spawn(Node {
                display: Display::None,
                ..default()
            })
            .id();
        app.world_mut().entity_mut(root).add_child(button);
        app.world_mut().entity_mut(button).remove::<Tooltip>();
        sync_player_music_like(app.world_mut());
        assert!(
            app.world().get::<Tooltip>(button).is_none(),
            "hidden desktop bar must not project UI"
        );
        app.world_mut().get_mut::<Node>(root).unwrap().display = Display::Flex;
        sync_player_music_like(app.world_mut());
        assert!(
            app.world().get::<Tooltip>(button).is_some(),
            "showing the bar restores projection"
        );
    }

    #[test]
    fn like_projection_reuses_unchanged_presentation_and_initializes_new_buttons() {
        let music = music_id(21);
        let (mut app, button) = like_projection_app(ready_state(&music, 1, false));
        render_like_button(app.world_mut());
        app.world_mut().clear_trackers();
        render_like_button(app.world_mut());
        assert!(
            !app.world()
                .entity(button)
                .get_ref::<super::LikeButtonProjection>()
                .unwrap()
                .is_changed()
        );
        assert!(!app.world().entity(button).get_ref::<Tooltip>().unwrap().is_changed());
        assert!(
            !app.world()
                .entity(button)
                .get_ref::<AccessibilityNode>()
                .unwrap()
                .is_changed()
        );
        let other = app.world_mut().spawn((super::CurrentMusicLikeButton, Button)).id();
        render_like_button(app.world_mut());
        assert_eq!(app.world().get::<Tooltip>(other).unwrap().text, "Like");
        app.world_mut().entity_mut(button).remove::<Tooltip>();
        render_like_button(app.world_mut());
        assert_eq!(app.world().get::<Tooltip>(button).unwrap().text, "Like");
        app.world_mut().resource_mut::<PlayerMusicLikeState>().confirmed = Some(true);
        render_like_button(app.world_mut());
        assert_eq!(app.world().get::<Tooltip>(other).unwrap().text, "Unlike");
        app.world_mut().insert_resource(build_i18n("zh-CN"));
        render_like_button(app.world_mut());
        assert_eq!(
            app.world().get::<Tooltip>(other).unwrap().text,
            app.world().resource::<crate::i18n::I18n>().t("player-unlike")
        );
    }

    fn assert_button_projection(state: PlayerMusicLikeState, expected_label: &str, disabled: bool, filled: bool) {
        let (mut app, button) = like_projection_app(state);
        render_like_button(app.world_mut());
        let entity = app.world().entity(button);
        let accessibility = entity.get::<AccessibilityNode>().expect("accessibility node");
        assert_eq!(accessibility.0.role(), Role::Button);
        assert_eq!(accessibility.0.label(), Some(expected_label));
        assert_eq!(accessibility.0.description(), Some("preserved description"));
        assert_eq!(accessibility.0.is_disabled(), disabled);
        assert_eq!(entity.contains::<InteractionDisabled>(), disabled);
        let expected_cursor = EntityCursor::System(if disabled {
            bevy::window::SystemCursorIcon::NotAllowed
        } else {
            bevy::window::SystemCursorIcon::Pointer
        });
        assert_eq!(entity.get::<EntityCursor>(), Some(&expected_cursor));
        assert_eq!(
            entity.get::<Tooltip>().map(|tooltip| tooltip.text.as_str()),
            Some(expected_label)
        );
        assert_eq!(
            entity.get::<ThemeFontColor>().map(|theme| theme.0.clone()),
            Some(tokens::TEXT_MUTED),
            "page projection must not rewrite the button font color"
        );
        assert_eq!(
            entity.get::<ThemeBackgroundColor>().map(|theme| theme.0.clone()),
            Some(tokens::BG_TRANSPARENT),
            "page projection must keep the button background transparent"
        );
        assert_eq!(
            entity.get::<ThemeBorderColor>().map(|theme| theme.0.clone()),
            Some(tokens::BG_TRANSPARENT),
            "page projection must keep the button border transparent"
        );
        let children = entity.get::<Children>().expect("like icon children");
        let outline = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconOutline>())
            .expect("outline icon");
        let filled_icon = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconFilled>())
            .expect("filled icon");
        let expected_outline = if filled {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        let expected_filled = if filled {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        assert_eq!(app.world().entity(outline).get::<Visibility>(), Some(&expected_outline));
        assert_eq!(
            app.world().entity(filled_icon).get::<Visibility>(),
            Some(&expected_filled)
        );
    }

    fn available(music_id: &str, revision: u64, is_liked: bool) -> GetMusicLikeStateReturn {
        GetMusicLikeStateReturn::Available(MusicLikeState {
            selection: None,
            requested_music_id: music_id.try_into().expect("valid music id"),
            resolved_music_id: music_id.try_into().expect("valid music id"),
            musiclist_id: "device:Favorites".to_string(),
            musiclist_revision: revision,
            is_liked,
        })
    }

    fn music_id(value: u128) -> String {
        uuid::Uuid::from_u128(value).to_string()
    }

    fn ready_state(music_id: &str, revision: u64, is_liked: bool) -> PlayerMusicLikeState {
        let mut state = PlayerMusicLikeState::default();
        let guard = state.begin_track(Some(music_id.to_string())).expect("track query");
        assert_eq!(
            state.apply_query(&guard, Ok(available(music_id, revision, is_liked))),
            LikeEffect::None
        );
        state
    }

    #[test]
    fn player_music_like_refreshes_the_original_after_a_group_change() {
        let id = music_id(1);
        let mut state = PlayerMusicLikeState::default();
        let query = state.begin_track(Some(id.clone())).unwrap();
        let GetMusicLikeStateReturn::Available(mut reply) = available(&id, 2, true) else {
            unreachable!()
        };
        reply.selection = Some(lianyin_share::structs::music::TrackSelection {
            member_id: 0,
            members: "[1,2]".into(),
        });
        let target = reply.selection.clone();
        state.apply_query(&query, Ok(GetMusicLikeStateReturn::Available(reply)));
        let mutation = state.begin_mutation().unwrap();
        assert_eq!(mutation.selection, target);
        let LikeEffect::SelectionChanged(refresh) = state.apply_mutation(
            &mutation,
            Ok(SetMusicLikedReturn::Rejected(
                MusicLikeUnavailableReason::SelectionChanged,
            )),
        ) else {
            panic!("stale action needs a fresh read")
        };
        assert_eq!(refresh.selection, query.selection);
        assert!(state.begin_mutation().is_none());
        state.apply_query(&refresh, Ok(available(&id, 2, false)));
        assert_eq!(state.confirmed, Some(false));
    }

    #[test]
    fn player_music_like_track_change_enters_loading_without_reusing_previous_state() {
        let music_a = music_id(1);
        let music_b = music_id(2);
        let mut state = ready_state(&music_a, 4, true);
        state.begin_track(Some(music_b.clone())).expect("new track query");
        assert_eq!(state.requested_music_id.as_deref(), Some(music_b.as_str()));
        assert_eq!(state.confirmed, None);
        assert_eq!(state.phase, PlayerMusicLikePhase::Loading);
    }

    #[test]
    fn player_music_like_stale_generation_cannot_replace_new_track() {
        let music_a = music_id(1);
        let music_b = music_a.clone();
        let member = |member_id: i64| {
            Some(lianyin_share::structs::music::TrackSelection {
                member_id,
                members: member_id.to_string(),
            })
        };
        let mut state = PlayerMusicLikeState::default();
        let stale = state
            .begin_selection(Some(music_a.clone()), member(1))
            .expect("first query");
        state
            .begin_selection(Some(music_b.clone()), member(2))
            .expect("same file, different position");
        assert_eq!(
            state.apply_query(&stale, Ok(available(&music_a, 1, true))),
            LikeEffect::None
        );
        assert_eq!(state.requested_music_id.as_deref(), Some(music_b.as_str()));
        assert_eq!(state.confirmed, None);
    }

    #[test]
    fn player_music_like_current_generation_requested_id_mismatch_fails_closed() {
        let requested = music_id(1);
        let mismatched = music_id(2);
        let mut state = PlayerMusicLikeState::default();
        let guard = state.begin_track(Some(requested)).expect("query");
        assert_eq!(
            state.apply_query(&guard, Ok(available(&mismatched, 1, true))),
            LikeEffect::None
        );
        assert_eq!(state.phase, PlayerMusicLikePhase::Unavailable);
        assert_eq!(state.confirmed, None);
    }

    #[test]
    fn player_music_like_lower_revision_cannot_overwrite_newer_state() {
        let music_a = music_id(1);
        let mut state = ready_state(&music_a, 10, true);
        let guard = state.query_current().expect("revision query");
        assert!(matches!(
            state.apply_query(&guard, Ok(available(&music_a, 9, false))),
            LikeEffect::Query(_)
        ));
        assert_eq!(state.confirmed, Some(true));
        assert_eq!(state.revision_floor, 10);
    }

    #[test]
    fn player_music_like_duplicate_tap_is_blocked_while_mutating() {
        let mut state = ready_state(&music_id(1), 2, false);
        let mutation = state.begin_mutation().expect("first mutation");
        assert!(mutation.desired_is_liked);
        assert!(state.begin_mutation().is_none());
        assert_eq!(state.confirmed, Some(false));
        assert_eq!(state.phase, PlayerMusicLikePhase::Mutating);
    }

    #[test]
    fn player_music_like_failure_restores_confirmed_state_and_warns_once() {
        let mut state = ready_state(&music_id(1), 2, false);
        let mutation = state.begin_mutation().expect("mutation");
        assert_eq!(state.apply_mutation(&mutation, Err(())), LikeEffect::Warning);
        assert_eq!(state.confirmed, Some(false));
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
        assert_eq!(state.apply_mutation(&mutation, Err(())), LikeEffect::None);
    }

    #[test]
    fn player_music_like_success_updates_visual_without_toast() {
        let music_a = music_id(1);
        let mut state = ready_state(&music_a, 2, false);
        let mutation = state.begin_mutation().expect("mutation");
        let next = match available(&music_a, 3, true) {
            GetMusicLikeStateReturn::Available(state) => state,
            GetMusicLikeStateReturn::Unavailable(_) => unreachable!(),
        };
        assert_eq!(
            state.apply_mutation(
                &mutation,
                Ok(SetMusicLikedReturn::Applied {
                    state: next,
                    changed: true,
                }),
            ),
            LikeEffect::None
        );
        assert_eq!(state.confirmed, Some(true));
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
    }

    #[test]
    fn player_music_like_musiclist_change_raises_revision_and_requeries() {
        let mut state = ready_state(&music_id(1), 2, false);
        let effect = state.observe_musiclist_updated("device:Favorites", 5);
        assert!(matches!(effect, LikeEffect::Query(_)));
        assert_eq!(state.revision_floor, 5);
        assert_eq!(state.phase, PlayerMusicLikePhase::Loading);
    }

    #[test]
    fn player_music_like_musiclist_change_before_identity_requeries_once() {
        let music = music_id(1);
        let mut state = PlayerMusicLikeState::default();
        state.begin_track(Some(music)).expect("initial query");
        assert!(matches!(
            state.observe_musiclist_updated("device:Favorites", 5),
            LikeEffect::Query(_)
        ));
        assert_eq!(
            state.observe_musiclist_updated("device:Favorites", 6),
            LikeEffect::None,
            "unknown identity must schedule at most one guarded requery"
        );
    }

    #[test]
    fn player_music_like_updated_before_mutation_applied_preserves_success_after_requery_failure() {
        let music = music_id(101);
        let mut state = ready_state(&music, 2, false);
        let mutation = state.begin_mutation().expect("mutation");
        let query = match state.observe_musiclist_updated("device:Favorites", 3) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("matching update starts requery, got {effect:?}"),
        };
        let applied_state = match available(&music, 3, true) {
            GetMusicLikeStateReturn::Available(state) => state,
            GetMusicLikeStateReturn::Unavailable(_) => unreachable!(),
        };

        assert_eq!(
            state.apply_mutation(
                &mutation,
                Ok(SetMusicLikedReturn::Applied {
                    state: applied_state,
                    changed: true,
                }),
            ),
            LikeEffect::None
        );
        assert_eq!(state.apply_query(&query, Err(())), LikeEffect::None);
        assert_eq!(state.confirmed, Some(true));
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
    }

    #[test]
    fn player_music_like_updated_before_mutation_applied_preserves_success_after_typed_unavailable_requery() {
        let music = music_id(108);
        let mut state = ready_state(&music, 2, false);
        let mutation = state.begin_mutation().expect("mutation");
        let query = match state.observe_musiclist_updated("device:Favorites", 3) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("matching update starts requery, got {effect:?}"),
        };
        let applied_state = match available(&music, 3, true) {
            GetMusicLikeStateReturn::Available(state) => state,
            GetMusicLikeStateReturn::Unavailable(_) => unreachable!(),
        };

        assert_eq!(
            state.apply_mutation(
                &mutation,
                Ok(SetMusicLikedReturn::Applied {
                    state: applied_state,
                    changed: true,
                }),
            ),
            LikeEffect::None
        );
        assert_eq!(
            state.apply_query(
                &query,
                Ok(GetMusicLikeStateReturn::Unavailable(
                    MusicLikeUnavailableReason::DefaultMusiclistUnavailable,
                )),
            ),
            LikeEffect::None
        );
        assert_eq!(state.confirmed, Some(true));
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
    }

    #[test]
    fn player_music_like_updated_before_mutation_applied_query_first_same_revision_converges_to_mutation() {
        let music = music_id(102);
        let mut state = ready_state(&music, 2, false);
        let mutation = state.begin_mutation().expect("mutation");
        let query = match state.observe_musiclist_updated("device:Favorites", 3) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("matching update starts requery, got {effect:?}"),
        };
        assert_eq!(
            state.apply_query(&query, Ok(available(&music, 3, false))),
            LikeEffect::None
        );
        assert!(
            state.begin_mutation().is_none(),
            "event query must not release mutation ownership"
        );
        let applied_state = match available(&music, 3, true) {
            GetMusicLikeStateReturn::Available(state) => state,
            GetMusicLikeStateReturn::Unavailable(_) => unreachable!(),
        };
        assert_eq!(
            state.apply_mutation(
                &mutation,
                Ok(SetMusicLikedReturn::Applied {
                    state: applied_state,
                    changed: true,
                }),
            ),
            LikeEffect::None
        );
        assert_eq!(state.confirmed, Some(true));
        assert_eq!(state.revision_floor, 3);
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
    }

    #[test]
    fn player_music_like_updated_before_mutation_applied_available_query_keeps_original_mutation_owner() {
        let music = music_id(103);
        let mut state = ready_state(&music, 2, false);
        let mutation = state.begin_mutation().expect("mutation");
        let query = match state.observe_musiclist_updated("device:Favorites", 3) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("matching update starts requery, got {effect:?}"),
        };
        state.apply_query(&query, Ok(available(&music, 3, false)));
        assert_eq!(state.phase, PlayerMusicLikePhase::Mutating);
        assert!(
            state.begin_mutation().is_none(),
            "query-first completion must produce zero new writes"
        );
        let applied_state = match available(&music, 3, true) {
            GetMusicLikeStateReturn::Available(state) => state,
            GetMusicLikeStateReturn::Unavailable(_) => unreachable!(),
        };
        assert_eq!(
            state.apply_mutation(
                &mutation,
                Ok(SetMusicLikedReturn::Applied {
                    state: applied_state,
                    changed: true,
                }),
            ),
            LikeEffect::None
        );
        assert_eq!(state.confirmed, Some(true));
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
    }

    #[test]
    fn player_music_like_updated_before_mutation_applied_unavailable_query_keeps_original_mutation_owner() {
        let music = music_id(104);
        let mut state = ready_state(&music, 2, false);
        let mutation = state.begin_mutation().expect("mutation");
        let query = match state.observe_musiclist_updated("device:Favorites", 3) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("matching update starts requery, got {effect:?}"),
        };
        state.apply_query(
            &query,
            Ok(GetMusicLikeStateReturn::Unavailable(
                MusicLikeUnavailableReason::DefaultMusiclistUnavailable,
            )),
        );
        assert_eq!(state.phase, PlayerMusicLikePhase::Mutating);
        assert!(
            state.begin_mutation().is_none(),
            "query-first completion must produce zero new writes"
        );
        assert_eq!(
            state.apply_mutation(
                &mutation,
                Ok(SetMusicLikedReturn::Rejected(
                    MusicLikeUnavailableReason::DefaultMusiclistUnavailable,
                )),
            ),
            LikeEffect::Warning
        );
        assert_eq!(state.confirmed, Some(false));
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
    }

    #[test]
    fn player_music_like_updated_before_mutation_applied_outer_error_query_keeps_original_mutation_owner() {
        let music = music_id(105);
        let mut state = ready_state(&music, 2, false);
        let mutation = state.begin_mutation().expect("mutation");
        let query = match state.observe_musiclist_updated("device:Favorites", 3) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("matching update starts requery, got {effect:?}"),
        };
        state.apply_query(&query, Err(()));
        assert_eq!(state.phase, PlayerMusicLikePhase::Mutating);
        assert!(
            state.begin_mutation().is_none(),
            "query-first completion must produce zero new writes"
        );
        assert_eq!(state.apply_mutation(&mutation, Err(())), LikeEffect::Warning);
        assert_eq!(state.confirmed, Some(false));
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
    }

    #[test]
    fn player_music_like_unknown_identity_requery_failure_allows_later_updated_retry_after_outer_error() {
        let music = music_id(106);
        let mut state = PlayerMusicLikeState::default();
        state.begin_track(Some(music.clone())).expect("initial query");
        let first = match state.observe_musiclist_updated("device:Favorites", 3) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("first unknown-identity update starts requery, got {effect:?}"),
        };
        state.apply_query(&first, Err(()));
        let retry = match state.observe_musiclist_updated("device:Favorites", 4) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("later update retries failed identity query, got {effect:?}"),
        };
        assert_eq!(
            state.observe_musiclist_updated("device:Favorites", 5),
            LikeEffect::None,
            "identity retry in flight must deduplicate matching updates"
        );
        assert_eq!(
            state.apply_query(&retry, Ok(available(&music, 6, true))),
            LikeEffect::None
        );
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
        assert_eq!(state.confirmed, Some(true));
        assert_eq!(state.identity_requery_in_flight, None);
        assert_eq!(state.query_in_flight, None);
    }

    #[test]
    fn player_music_like_unknown_identity_requery_failure_allows_later_updated_retry_after_typed_unavailable() {
        let music = music_id(107);
        let mut state = PlayerMusicLikeState::default();
        state.begin_track(Some(music.clone())).expect("initial query");
        let first = match state.observe_musiclist_updated("device:Favorites", 3) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("first unknown-identity update starts requery, got {effect:?}"),
        };
        state.apply_query(
            &first,
            Ok(GetMusicLikeStateReturn::Unavailable(
                MusicLikeUnavailableReason::DefaultMusiclistUnavailable,
            )),
        );
        let retry = match state.observe_musiclist_updated("device:Favorites", 4) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("later update retries unavailable identity query, got {effect:?}"),
        };
        assert_eq!(
            state.observe_musiclist_updated("device:Favorites", 5),
            LikeEffect::None,
            "identity retry in flight must deduplicate matching updates"
        );
        assert_eq!(
            state.apply_query(&retry, Ok(available(&music, 6, false))),
            LikeEffect::None
        );
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
        assert_eq!(state.confirmed, Some(false));
        assert_eq!(state.identity_requery_in_flight, None);
        assert_eq!(state.query_in_flight, None);
    }

    #[test]
    fn player_music_like_unknown_identity_event_revision_does_not_poison_default_query() {
        let music = music_id(2);
        let mut state = PlayerMusicLikeState::default();
        state.begin_track(Some(music.clone())).expect("initial query");
        let requery = match state.observe_musiclist_updated("unrelated:HighRevision", 999) {
            LikeEffect::Query(guard) => guard,
            effect => panic!("unknown identity event must schedule one guarded query, got {effect:?}"),
        };
        assert_eq!(
            state.revision_floor, 0,
            "an unknown musiclist cannot contribute its revision to the default-list floor"
        );
        assert_eq!(
            state.observe_musiclist_updated("unrelated:HighRevision", 1_000),
            LikeEffect::None,
            "repeated unknown events must not schedule a second query"
        );
        assert_eq!(
            state.apply_query(&requery, Ok(available(&music, 2, true))),
            LikeEffect::None,
            "the legitimate lower-revision default result must not enter stale retry"
        );
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
        assert_eq!(state.confirmed, Some(true));
    }

    #[test]
    fn player_music_like_page_exit_ignores_late_result() {
        let mut state = PlayerMusicLikeState::default();
        let music_a = music_id(1);
        let stale = state.begin_track(Some(music_a.clone())).expect("query");
        state.exit_page();
        assert_eq!(
            state.apply_query(&stale, Ok(available(&music_a, 1, true))),
            LikeEffect::None
        );
        assert_eq!(state.requested_music_id, None);
        assert_eq!(state.phase, PlayerMusicLikePhase::Neutral);
    }

    #[test]
    fn player_music_like_button_projection_covers_ready_pending_and_unavailable_phases() {
        assert_button_projection(PlayerMusicLikeState::default(), "Like unavailable", true, false);

        let music = music_id(10);
        let mut loading = PlayerMusicLikeState::default();
        loading.begin_track(Some(music.clone())).expect("loading query");
        assert_button_projection(loading, "Loading like state", true, false);

        let mut unavailable = PlayerMusicLikeState::default();
        let guard = unavailable.begin_track(Some(music.clone())).expect("unavailable query");
        unavailable.apply_query(&guard, Err(()));
        assert_button_projection(unavailable, "Like unavailable", true, false);

        assert_button_projection(ready_state(&music, 2, false), "Like", false, false);
        assert_button_projection(ready_state(&music, 2, true), "Unlike", false, true);

        let mut mutating = ready_state(&music, 2, true);
        mutating.begin_mutation().expect("mutating");
        assert_button_projection(mutating, "Loading like state", true, true);
    }

    // T2: App scheduling is required to prove that the page-local semantic
    // button remains undecorated through hover/pressed/disabled updates.
    #[test]
    fn player_music_like_button_visual_tracks_outline_fill_without_decoration() {
        let music = music_id(20);
        let (mut app, button) = like_projection_app(ready_state(&music, 1, false));
        app.insert_resource(ui_widget::UiTheme::from_id(ui_widget::ThemeId::default()))
            .add_plugins(ui_widget::ButtonPlugin);

        render_like_button(app.world_mut());
        app.update();
        let entity = app.world().entity(button);
        assert!(entity.contains::<Button>());
        assert_eq!(entity.get::<ThemeBackgroundColor>().unwrap().0, tokens::BG_TRANSPARENT);
        assert_eq!(entity.get::<ThemeBorderColor>().unwrap().0, tokens::BG_TRANSPARENT);
        let node = entity.get::<Node>().unwrap();
        assert!(matches!(node.min_width, Val::Px(value) if value >= 44.0));
        assert!(matches!(node.min_height, Val::Px(value) if value >= 44.0));

        let children = entity.get::<Children>().expect("like icon children");
        let outline = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconOutline>())
            .expect("outline icon");
        let filled = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconFilled>())
            .expect("filled icon");
        assert_eq!(
            app.world().entity(outline).get::<Visibility>(),
            Some(&Visibility::Inherited)
        );
        assert_eq!(
            app.world().entity(filled).get::<Visibility>(),
            Some(&Visibility::Hidden)
        );

        app.world_mut().entity_mut(button).insert((Hovered(true), Pressed));
        app.update();
        let entity = app.world().entity(button);
        assert_eq!(entity.get::<ThemeBackgroundColor>().unwrap().0, tokens::BG_TRANSPARENT);
        assert_eq!(entity.get::<ThemeBorderColor>().unwrap().0, tokens::BG_TRANSPARENT);

        app.insert_resource(ready_state(&music, 2, true));
        render_like_button(app.world_mut());
        app.update();
        let entity = app.world().entity(button);
        assert_eq!(entity.get::<ThemeBackgroundColor>().unwrap().0, tokens::BG_TRANSPARENT);
        assert_eq!(entity.get::<ThemeBorderColor>().unwrap().0, tokens::BG_TRANSPARENT);
        let children = entity.get::<Children>().expect("like icon children");
        let outline = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconOutline>())
            .expect("outline icon");
        let filled = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconFilled>())
            .expect("filled icon");
        assert_eq!(
            app.world().entity(outline).get::<Visibility>(),
            Some(&Visibility::Hidden)
        );
        assert_eq!(
            app.world().entity(filled).get::<Visibility>(),
            Some(&Visibility::Inherited)
        );
        assert_eq!(
            entity.get::<Tooltip>().map(|tooltip| tooltip.text.as_str()),
            Some("Unlike")
        );

        let mut liked_mutating = ready_state(&music, 3, true);
        liked_mutating.begin_mutation().unwrap();
        app.insert_resource(liked_mutating);
        render_like_button(app.world_mut());
        app.update();
        let entity = app.world().entity(button);
        assert!(entity.contains::<InteractionDisabled>());
        assert_eq!(entity.get::<ThemeBackgroundColor>().unwrap().0, tokens::BG_TRANSPARENT);
        assert_eq!(entity.get::<ThemeBorderColor>().unwrap().0, tokens::BG_TRANSPARENT);

        let mut unliked_mutating = ready_state(&music, 4, false);
        unliked_mutating.begin_mutation().unwrap();
        app.insert_resource(unliked_mutating);
        render_like_button(app.world_mut());
        app.update();
        let entity = app.world().entity(button);
        assert!(entity.contains::<InteractionDisabled>());
        assert_eq!(entity.get::<ThemeBackgroundColor>().unwrap().0, tokens::BG_TRANSPARENT);
        assert_eq!(entity.get::<ThemeBorderColor>().unwrap().0, tokens::BG_TRANSPARENT);
        let children = entity.get::<Children>().expect("like icon children");
        let outline = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconOutline>())
            .expect("outline icon");
        let filled = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconFilled>())
            .expect("filled icon");
        assert_eq!(
            app.world().entity(outline).get::<Visibility>(),
            Some(&Visibility::Inherited)
        );
        assert_eq!(
            app.world().entity(filled).get::<Visibility>(),
            Some(&Visibility::Hidden)
        );
    }

    #[tokio::test]
    async fn player_music_like_localized_remote_alias_queries_local_canonical_state_without_remote_fetch() {
        let alias = music_id(11);
        let canonical = music_id(12);
        let mut state = PlayerMusicLikeState::default();
        let guard = state.begin_track(Some(alias.clone())).expect("query");
        let mut task = query_task(guard);
        let run = task.0.take().expect("query task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("local like query") {
                Ivk::GetMusicLikeState(reply, params) => {
                    assert_eq!(params.music_id.as_str(), alias);
                    reply
                        .send(Ok(GetMusicLikeStateReturn::Available(MusicLikeState {
                            selection: None,
                            requested_music_id: params.music_id,
                            resolved_music_id: canonical.as_str().try_into().expect("canonical id"),
                            musiclist_id: "device:Favorites".to_string(),
                            musiclist_revision: 8,
                            is_liked: true,
                        })))
                        .expect("query reply");
                }
                _ => panic!("expected only local GetMusicLikeState invoke"),
            }
            assert!(ivk_rx.try_recv().is_err(), "query must not start a remote invoke");
        });
        let mut queue = run(InvokeSender { ivk_tx }).await.expect("query command queue");
        responder.await.expect("query responder");
        let mut app = like_task_app(state);
        queue.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(app.world().resource::<PlayerMusicLikeState>().confirmed, Some(true));
    }

    #[tokio::test]
    async fn player_music_like_failure_async_completion_restores_button_and_warns_once() {
        let music = music_id(21);
        let mut state = ready_state(&music, 2, false);
        let guard = state.begin_mutation().expect("mutation");
        let i18n = build_i18n("en");
        let mut task = mutation_task(guard, i18n.clone());
        let run = task.0.take().expect("mutation task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("set liked invoke") {
                Ivk::SetMusicLiked(reply, params) => {
                    assert!(params.is_liked);
                    reply.send(Err(anyhow::anyhow!("offline"))).expect("failure reply");
                }
                _ => panic!("expected SetMusicLiked invoke"),
            }
        });
        let mut queue = run(InvokeSender { ivk_tx }).await.expect("mutation command queue");
        responder.await.expect("mutation responder");
        let mut app = like_task_app(state);
        queue.apply(app.world_mut());
        app.world_mut().flush();
        let state = app.world().resource::<PlayerMusicLikeState>();
        assert_eq!(state.confirmed, Some(false));
        assert_eq!(state.phase, PlayerMusicLikePhase::Ready);
        assert_eq!(app.world().resource::<ToastMessages>().0.len(), 1);
        let button = app
            .world_mut()
            .query_filtered::<Entity, With<super::CurrentMusicLikeButton>>()
            .single(app.world())
            .expect("like button");
        assert!(!app.world().entity(button).contains::<InteractionDisabled>());
    }

    #[test]
    fn player_music_like_tap_observer_disables_during_mutation_and_deduplicates_request() {
        let music = music_id(25);
        let state = ready_state(&music, 2, false);
        let mut app = like_task_app(state);
        app.init_resource::<CapturedAsyncTasks>()
            .add_observer(super::on_player_music_like_activate)
            .add_observer(capture_async_task);
        let button = app
            .world_mut()
            .query_filtered::<Entity, With<super::CurrentMusicLikeButton>>()
            .single(app.world())
            .expect("like button");

        app.world_mut().trigger(TapActivate { entity: button });
        app.update();
        assert!(app.world().entity(button).contains::<InteractionDisabled>());
        assert_eq!(app.world().resource::<CapturedAsyncTasks>().0.len(), 1);
        assert_eq!(
            app.world().resource::<PlayerMusicLikeState>().phase,
            PlayerMusicLikePhase::Mutating
        );

        let other = app.world_mut().spawn((super::CurrentMusicLikeButton, Button)).id();
        app.world_mut().trigger(TapActivate { entity: other });
        app.update();
        render_like_button(app.world_mut());
        assert!(app.world().entity(other).contains::<InteractionDisabled>());
        assert_eq!(
            app.world().resource::<CapturedAsyncTasks>().0.len(),
            1,
            "duplicate tap must not emit a second mutation task"
        );
    }

    #[tokio::test]
    async fn player_music_like_success_async_completion_emits_no_toast() {
        let music = music_id(31);
        let mut state = ready_state(&music, 2, false);
        let guard = state.begin_mutation().expect("mutation");
        let mut task = mutation_task(guard, build_i18n("en"));
        let run = task.0.take().expect("mutation task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("set liked invoke") {
                Ivk::SetMusicLiked(reply, params) => reply
                    .send(Ok(SetMusicLikedReturn::Applied {
                        state: MusicLikeState {
                            selection: None,
                            requested_music_id: params.music_id.clone(),
                            resolved_music_id: params.music_id,
                            musiclist_id: "device:Favorites".to_string(),
                            musiclist_revision: 3,
                            is_liked: true,
                        },
                        changed: true,
                    }))
                    .expect("success reply"),
                _ => panic!("expected SetMusicLiked invoke"),
            }
        });
        let mut queue = run(InvokeSender { ivk_tx }).await.expect("mutation command queue");
        responder.await.expect("mutation responder");
        let (mut app, button) = like_projection_app(state);
        let other = app.world_mut().spawn((super::CurrentMusicLikeButton, Button)).id();
        queue.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(app.world().resource::<PlayerMusicLikeState>().confirmed, Some(true));
        assert!(app.world().resource::<ToastMessages>().0.is_empty());
        assert_eq!(app.world().get::<Tooltip>(other).unwrap().text, "Unlike");
        assert!(!app.world().entity(other).contains::<InteractionDisabled>());
        let entity = app.world().entity(button);
        assert_eq!(
            entity.get::<ThemeFontColor>().map(|theme| theme.0.clone()),
            Some(tokens::TEXT_MUTED)
        );
        assert_eq!(
            entity.get::<ThemeBackgroundColor>().map(|theme| theme.0.clone()),
            Some(tokens::BG_TRANSPARENT)
        );
        assert_eq!(
            entity.get::<ThemeBorderColor>().map(|theme| theme.0.clone()),
            Some(tokens::BG_TRANSPARENT)
        );
        let children = entity.get::<Children>().expect("like icon children");
        let outline = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconOutline>())
            .expect("outline icon");
        let filled = children
            .iter()
            .find(|child| app.world().entity(*child).contains::<CurrentMusicLikeIconFilled>())
            .expect("filled icon");
        assert_eq!(
            app.world().entity(outline).get::<Visibility>(),
            Some(&Visibility::Hidden)
        );
        assert_eq!(
            app.world().entity(filled).get::<Visibility>(),
            Some(&Visibility::Inherited)
        );
        assert_eq!(
            entity.get::<Tooltip>().map(|tooltip| tooltip.text.as_str()),
            Some("Unlike")
        );
        let accessibility = entity.get::<AccessibilityNode>().expect("accessibility node");
        assert_eq!(accessibility.0.label(), Some("Unlike"));
        assert!(!accessibility.0.is_disabled());
        assert!(!entity.contains::<InteractionDisabled>());
    }
}

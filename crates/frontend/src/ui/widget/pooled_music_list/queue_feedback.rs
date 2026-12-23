//! The queue only owns the row affordance. Playback owns cancellation, retry and permissions.
use super::*;
use crate::ui::playback_projection::{can_retry_source, current_zone::CurrentZonePlaybackProjection};
use bevy::{ui::InteractionDisabled, ui_widgets::observe};
use lianyin_share::structs::{
    permission::Permissions, player_state::PlaybackControlAction, query::PlayCursor, zone_control::ZoneEntryRef,
};
use ui_widget::design_system as ds;

#[derive(Component, PartialEq, Eq, Clone)]
pub(super) struct Action {
    entry: ZoneEntryRef,
    kind: Kind,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Cancel,
    Retry,
}

impl Action {
    fn current(projection: &CurrentZonePlaybackProjection) -> Option<Self> {
        let state = projection.snapshot()?;
        let kind = if can_retry_source(state) {
            Kind::Retry
        } else if state
            .playback_control
            .is_some_and(|control| control.waiting_for_playback && control.next_action == PlaybackControlAction::Pause)
        {
            Kind::Cancel
        } else {
            return None;
        };
        let PlayCursor::ExplicitEntry { entry_id } = state.play_cursor.as_ref()? else {
            return None;
        };
        if state.has_input_background() {
            return None;
        }
        Some(Self {
            kind,
            entry: ZoneEntryRef {
                target: projection.target()?.clone(),
                queue_id: state.music_list_id.clone()?,
                entry_id: entry_id.clone(),
            },
        })
    }

    fn matches(&self, item: &MusicListItem, row: Entity, sources: &MusicListSources) -> bool {
        item.playlist_track
            .as_ref()
            .is_some_and(|track| track.entry_id == self.entry.entry_id && track.playlist_id == self.entry.queue_id)
            && sources
                .get(row)
                .and_then(|source| source.zone_queue.as_ref())
                .is_some_and(|queue| queue.queue_id == self.entry.queue_id && queue.target == self.entry.target)
    }

    fn allowed(&self, cache: &PlayerStateCache) -> bool {
        cache.effective_current_target() == Some(&self.entry.target)
            && cache.current_action_allowed(Permissions::ZONE_TRANSPORT)
    }
}

fn activate(
    event: On<TapActivate>,
    buttons: Query<&Action>,
    rows: Query<&PooledMusicData, Without<NeedRebind>>,
    projection: Res<CurrentZonePlaybackProjection>,
    cache: Res<PlayerStateCache>,
    sources: MusicListSources,
    mut commands: Commands,
) {
    let (Ok(action), Some((row, _))) = (buttons.get(event.entity), sources.rows.slot(event.entity)) else {
        return;
    };
    if Action::current(&projection).as_ref() == Some(action)
        && action.allowed(&cache)
        && rows.get(row).is_ok_and(|data| action.matches(&data.0, row, &sources))
    {
        commands.trigger(super::super::control_bar::CtrlPlay);
    }
}

// Both queue surfaces can be mounted. Only the affected entry gets a button.
// A recycled row keeps the metadata assigned by Bind, never the previous entry's status.
pub(super) fn sync(
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    cache: Option<Res<PlayerStateCache>>,
    i18n: Option<Res<crate::i18n::I18n>>,
    sources: MusicListSources,
    rows: Query<Ref<PooledMusicData>>,
    source_changes: Query<(), Changed<MusicListDataSource>>,
    bars: Query<(Entity, &Children), With<PooledMusicActionsBar>>,
    actions: Query<(&Action, Has<InteractionDisabled>)>,
    children: Query<&Children>,
    mut labels: Query<(&mut Text, Option<&Credit>), Or<(With<PooledMusicSource>, With<Credit>)>>,
    discovery: Option<Res<crate::emit_handler::FrontendNetworkRefreshState>>,
    mut commands: Commands,
) {
    let Some(i18n) = i18n else { return };
    if bars.is_empty() {
        return;
    }
    let current = projection.as_deref().and_then(Action::current);
    if current.is_none() && actions.is_empty() {
        return;
    }
    let providers_changed = discovery.as_ref().is_some_and(|d| d.is_changed());
    if !projection.as_ref().is_some_and(|p| p.is_changed())
        && !cache.as_ref().is_some_and(|c| c.is_changed())
        && !providers_changed
        && source_changes.is_empty()
        && !rows.iter().any(|data| data.is_changed())
    {
        return;
    }
    for (bar, buttons) in &bars {
        let Some((row, _)) = sources.rows.slot(bar) else {
            continue;
        };
        let Ok(data) = rows.get(row) else { continue };
        let previous = buttons
            .iter()
            .find_map(|id| actions.get(id).ok().map(|(a, d)| (id, a, d)));
        let next = current.as_ref().filter(|a| a.matches(&data.0, row, &sources));
        if previous.is_none() && next.is_none() {
            continue;
        }
        let disabled = !next.is_some_and(|a| cache.as_deref().is_some_and(|cache| a.allowed(cache)));
        if let Some((id, action, was_disabled)) = previous {
            if Some(action) != next {
                // The retry control disappears on success. Keep focus in the queue
                // so the enclosing popover doesn't interpret that as a dismissal.
                commands.queue(move |world: &mut World| {
                    ui_widget::focus::leave_subtree(world, id, row);
                    if let Ok(button) = world.get_entity_mut(id) {
                        button.despawn();
                    }
                });
            } else {
                if disabled != was_disabled {
                    if disabled {
                        commands.entity(id).insert(InteractionDisabled);
                    } else {
                        commands.entity(id).remove::<InteractionDisabled>();
                    }
                }
                if !data.is_changed() && !providers_changed {
                    continue;
                }
            }
        }
        let status = next.map(|action| {
            let (label, status, kind) = match action.kind {
                Kind::Cancel => ("player-queue-cancel", "player-queue-preparing", ds::ButtonKind::Ghost),
                Kind::Retry => ("player-queue-retry", "player-queue-failed", ds::ButtonKind::Secondary),
            };
            if previous.is_none_or(|(_, old, _)| old != action) {
                let mut button = commands.spawn((
                    Name::new("queue-recovery"),
                    action.clone(),
                    Node::default(),
                    ds::button_root(kind),
                    observe(activate),
                    children![ds::button_label(i18n.t(label))],
                ));
                if disabled {
                    button.insert(InteractionDisabled);
                }
                let id = button.id();
                commands.entity(bar).insert_children(0, &[id]);
            }
            i18n.t(status)
        });
        if status.is_none() && data.is_changed() {
            continue;
        }
        let live = queue_live_label(&data.0, discovery.as_deref().and_then(|d| d.clients()), &i18n);
        for child in children.iter_descendants(row) {
            let Ok((mut text, credit)) = labels.get_mut(child) else {
                continue;
            };
            let value = match (&status, credit) {
                (Some(_), Some(Credit::Album)) => String::new(),
                (Some(label), _) => label.clone(),
                (None, Some(credit)) => credit.value(&data.0.music, live.as_ref(), false),
                (None, None) => music_source(&data.0, None, live.as_ref(), None),
            };
            text.set_if_neq(Text::new(value));
        }
    }
}

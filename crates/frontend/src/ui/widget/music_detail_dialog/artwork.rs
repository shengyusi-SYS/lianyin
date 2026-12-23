//! Keep manual demand bound to the source captured when the menu opened.
use super::super::{
    pooled_card_grid::PooledCardCover,
    pooled_music_list::{RequestRemoteSongCover, SongCoverSettled},
};
use super::*;
use crate::i18n::I18n;

#[derive(Component)]
struct Fetch {
    owner: Entity,
    remote: Option<RequestRemoteSongCover>,
    pending: bool,
    failed: bool,
    label: Entity,
}

pub(super) fn install(app: &mut App) {
    app.add_observer(fetch)
        .add_observer(settled)
        .add_systems(Update, on_cover_loaded);
}

// A cached hash can outlive its image. Wait for the shared native loader
// to settle before offering a manual retry for that specific hash.
fn on_cover_loaded(
    details: Query<(Entity, &MusicDetailState)>,
    changed: Query<&PooledCardCover, Changed<PooledCardCover>>,
    mut commands: Commands,
) {
    for (owner, state) in &details {
        if changed
            .get(state.view.cover)
            .is_ok_and(|cover| cover.loaded && !cover.cover_hash.is_empty())
        {
            commands.queue(move |world: &mut World| sync(world, owner));
        }
    }
}

fn retry_cached_image(world: &mut World, owner: Entity) {
    let Some(view) = live_detail(world, owner).map(|s| s.view) else {
        return;
    };
    if world.get::<Visibility>(view.cover_fallback) == Some(&Visibility::Inherited)
        && let Some(mut cover) = world.get_mut::<PooledCardCover>(view.cover)
        && !cover.cover_hash.is_empty()
        && cover.loaded
    {
        cover.loaded = false;
    }
}

pub(super) fn mount(world: &mut World, owner: Entity, cover: Entity, remote: Option<RequestRemoteSongCover>) -> Entity {
    let (button, hovered, tab, mut classes) = ds::button_root(ds::ButtonKind::Secondary);
    classes.add("ordinary-track-fetch");
    let label = world.spawn(ds::button_label(String::new())).id();
    let action = world
        .spawn((
            ChildOf(cover),
            Name::new("track_file_fetch_cover"),
            button,
            hovered,
            tab,
            classes,
            Node::default(),
            Fetch {
                owner,
                remote,
                pending: false,
                failed: false,
                label,
            },
        ))
        .id();
    world.entity_mut(label).insert(ChildOf(action));
    action
}

pub(super) fn sync(world: &mut World, owner: Entity) {
    let Some(state) = live_detail(world, owner) else { return };
    let view = state.view;
    let Some(action) = world.get::<Fetch>(view.fetch) else {
        return;
    };
    let meta = &state.detail.display_music().meta;
    let remote = action.remote.as_ref().and_then(|route| route.detail_status(world));
    let hash = remote
        .and_then(|(_, hash)| hash)
        .unwrap_or_else(|| {
            if meta.cover_hash.is_empty() {
                &meta.album_cover_hash
            } else {
                &meta.cover_hash
            }
        })
        .to_owned();
    let allowed = if action.remote.is_some() {
        remote.is_some()
    } else {
        !state.unmaterialized_remote && state.file_snapshot_known && state.detail.catalog_music_id != MusicId::default()
    };
    let missing = hash.is_empty()
        || (world
            .get::<PooledCardCover>(view.cover)
            .is_some_and(|c| c.cover_hash == hash && c.loaded)
            && world.get::<Visibility>(view.cover_fallback) == Some(&Visibility::Inherited));
    let visible = missing && allowed;
    let pending = action.pending || remote.is_some_and(|(pending, _)| pending);
    let disabled = pending || state.busy || !visible;
    let label = action.label;
    let key = if pending {
        "music-detail-cover-pending"
    } else if action.failed {
        "music-detail-cover-retry"
    } else {
        "music-item-fetch-cover"
    };
    let mut cover = world.get_mut::<PooledCardCover>(view.cover).expect("track file cover");
    if cover.cover_hash != hash {
        cover.cover_hash = hash;
        cover.loaded = cover.cover_hash.is_empty();
        world.entity_mut(view.cover).insert(ImageNode::default());
        world.entity_mut(view.cover_fallback).insert(Visibility::Inherited);
    }
    let caption = world.resource::<I18n>().t(key);
    if let Some(mut text) = world.get_mut::<Text>(label)
        && text.0 != caption
    {
        text.0 = caption;
    }
    ui_widget::focus::set_display(
        world,
        view.cover_fallback,
        if visible { Display::None } else { Display::Flex },
        view.close,
    );
    ui_widget::focus::set_display(
        world,
        view.fetch,
        if visible { Display::Flex } else { Display::None },
        view.close,
    );
    presentation::set_disabled(world, view.fetch, disabled);
}

fn settled(ev: On<SongCoverSettled>, mut actions: Query<&mut Fetch>, mut commands: Commands) {
    for mut action in &mut actions {
        if action.remote.as_ref().is_some_and(|request| request.same_source(&ev.0)) {
            let owner = action.owner;
            action.failed = action.pending;
            action.pending = false;
            commands.queue(move |world: &mut World| {
                retry_cached_image(world, owner);
                sync(world, owner)
            });
        }
    }
}

fn fetch(ev: On<TapActivate>, mut commands: Commands, buttons: Query<(), With<Fetch>>) {
    let id = ev.entity;
    if !buttons.contains(id) {
        return;
    }
    commands.queue(move |world: &mut World| {
        let Some(action) = world.get::<Fetch>(id) else { return };
        let owner = action.owner;
        let Some(state) = live_detail(world, owner) else { return };
        if state.busy || action.pending || world.get::<bevy::ui::InteractionDisabled>(id).is_some() {
            return;
        }
        let music_id = state.detail.catalog_music_id.clone();
        let remote = action.remote.clone();
        if let Some(request) = &remote
            && !matches!(request.detail_status(world), Some((false, _)))
        {
            sync(world, owner);
            return;
        }
        world.get_mut::<Fetch>(id).unwrap().pending = true;
        sync(world, owner);
        if let Some(request) = remote {
            world.trigger(request);
            return;
        }
        world.trigger(AsyncTask::spawn(async move |sender| {
            let result = sender
                .ensure_covers(lianyin_share::structs::invoke::EnsureCoversInvoke {
                    music_ids: vec![music_id.clone()],
                    manual: true,
                    ..default()
                })
                .await;
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| {
                let Some(mut action) = world.get_mut::<Fetch>(id) else {
                    return;
                };
                action.pending = false;
                // EnsureCovers can settle without an image. Only a concrete
                // metadata hash supersedes the retry button.
                action.failed = true;
                if result.is_ok() {
                    retry_cached_image(world, owner);
                    reload_affected(world, |candidate| *candidate == music_id);
                }
                sync(world, owner);
            });
            Ok(queue)
        }));
    });
}

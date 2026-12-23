use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Activate, RequestClose, observe},
};
use bevy_flair::prelude::*;
use lianyin_share::structs::{
    invoke::{GetAlbumTracksInvoke, InvokeSenderTrait},
    music::MusicMeta,
};
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{TapActivate, ThemeTextColor, tokens};

use crate::{
    i18n::I18n,
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    ui::{player_state_cache::PlayerStateCache, widget::control_bar::format_time_ms},
};

use super::{
    SearchState,
    album_shelf::{ShelfAlbum, album_art},
};
use crate::ui::{
    catalog_source::{CatalogSource, DetailKind},
    view::catalog_detail::play_selection,
};

const PREVIEW_BATCH: u32 = 48;

#[derive(Component)]
struct Preview;

#[derive(Component)]
struct PreviewTracks {
    album: ShelfAlbum,
    items: Vec<MusicMeta>,
}

pub(super) fn open(album: ShelfAlbum) -> impl Bundle {
    observe(
        move |event: On<TapActivate>,
              parents: Query<&ChildOf>,
              homes: Query<(), With<SearchState>>,
              previews: Query<(), With<Preview>>,
              mut commands: Commands| {
            let opener = event.entity;
            if !previews.is_empty() {
                return;
            }
            let Some(home) = parents
                .iter_ancestors(opener)
                .find(|ancestor| homes.contains(*ancestor))
            else {
                return;
            };
            let album = album.clone();
            commands.queue(move |world: &mut World| mount(world, home, opener, album));
        },
    )
}

fn mount(world: &mut World, home: Entity, opener: Entity, album: ShelfAlbum) {
    if world.get_entity(home).is_err() {
        return;
    }
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let count = crate::ui::view::music::category_count(&i18n, album.release.song_count, "home-album-preview-count");
    let subtitle = [album.byline(), count]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let cover = album_art(
        &album.release,
        &icons,
        Node {
            width: Val::Px(48.0),
            height: Val::Px(48.0),
            border_radius: BorderRadius::ZERO,
            ..default()
        },
    );
    let heading = album.release.name.clone();
    let close_label = i18n.t("home-album-preview-close");
    let root = match world.spawn_scene(ds::modal(
        "home-album-preview".into(),
        opener,
        bsn_list! {
            @ds::dialog_shell(bsn_list! {
                Node::default() ClassList::new("home-album-preview-heading") Children [
                    Text(heading) ClassList::new("ly-dialog-title")
                    --
                    Text(subtitle) ClassList::new("ly-dialog-description")
                ]
                --
                @ds::icon_button(close_label, bsn_list! { @ds::svg_icon(icons.x()) }, ButtonKind::Ghost)
                    on(|event: On<Activate>, mut commands: Commands| {
                        commands.trigger(RequestClose { source: event.entity });
                    })
            }, (), ())
        },
    )) {
        Ok(entity) => entity.id(),
        Err(error) => {
            error!(?error, "could not mount home album preview");
            return;
        }
    };
    world.entity_mut(root).insert((
        ChildOf(home),
        Name::new("home-album-preview"),
        Preview,
        ClassList::new("barrier ly-standard-dialog-overlay"),
    ));
    let dialog = world.get::<ds::ModalParts>(root).expect("modal has a panel").dialog;
    world
        .entity_mut(dialog)
        .insert(ClassList::new("dialog ly-standard-dialog home-album-preview-panel"));
    let shell = world
        .get::<Children>(dialog)
        .and_then(|children| children.iter().find_map(|entity| world.get::<ds::DialogShell>(entity)))
        .cloned()
        .expect("home album preview has a shell");
    world
        .entity_mut(shell.header)
        .insert(ClassList::new("ly-dialog-header ly-standard-dialog-header"));
    let cover = world.spawn((cover, ClassList::new("home-album-preview-cover"))).id();
    world.entity_mut(shell.header).insert_children(0, &[cover]);
    world.entity_mut(shell.footer).insert(Node {
        display: Display::None,
        ..default()
    });
    world
        .entity_mut(shell.body)
        .insert((
            ClassList::new("ly-dialog-body ly-standard-dialog-body home-album-preview-tracks"),
            PreviewTracks {
                album: album.clone(),
                items: Vec::new(),
            },
        ))
        .with_child((Text::new(i18n.t("loading")), ui_widget::ui_text_font(13.0)));
    world.commands().trigger(load(shell.body, None, album, 0));
}

fn load(owner: Entity, action: Option<Entity>, album: ShelfAlbum, offset: u32) -> AsyncTask {
    AsyncTask::spawn(async move |sender| {
        let result = sender
            .get_album_tracks(GetAlbumTracksInvoke {
                continuation: None,
                object_id: album
                    .release
                    .catalog
                    .as_ref()
                    .map(|reference| reference.object_id.clone())
                    .unwrap_or_default(),
                scope: album
                    .release
                    .catalog
                    .as_ref()
                    .map(|reference| reference.scope.clone())
                    .unwrap_or_default(),
                album: album.release.album_name.clone(),
                album_artist: album.release.album_artist.clone(),
                offset,
                limit: PREVIEW_BATCH,
                related_offset: 0,
                related_limit: 1,
            })
            .await;
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| {
            if world.get::<PreviewTracks>(owner).is_none() {
                return;
            }
            let i18n = world.resource::<I18n>().clone();
            let icons = world.resource::<ResSvgIcons>().icons.clone();
            if let Some(action) = action {
                world.entity_mut(action).despawn();
            }
            if offset == 0 {
                world.entity_mut(owner).despawn_children();
            }
            match result {
                Ok(result) => {
                    let next_offset = offset + result.tracks.len() as u32;
                    world.entity_mut(owner).with_children(|list| {
                        if result.tracks.is_empty() && offset == 0 {
                            list.spawn((Text::new(i18n.t("songs-empty-title")), ui_widget::ui_text_font(13.0)));
                        }
                        for (index, track) in result.tracks.iter().enumerate() {
                            list.spawn(track_button(track, offset as usize + index, owner, &icons));
                        }
                        if result.has_more {
                            list.spawn(load_button(
                                owner,
                                album,
                                next_offset,
                                i18n.t("home-album-preview-more"),
                            ));
                        }
                    });
                    if let Some(mut state) = world.get_mut::<PreviewTracks>(owner) {
                        state.items.extend(result.tracks);
                    }
                }
                Err(error) => {
                    warn!(%error, "home album preview query failed");
                    world
                        .entity_mut(owner)
                        .with_child(load_button(owner, album, offset, i18n.t("home-albums-retry")));
                }
            }
        });
        Ok(commands)
    })
}

fn load_button(owner: Entity, album: ShelfAlbum, offset: u32, label: String) -> impl Bundle {
    (
        ds::labelled_button(label, ButtonKind::Ghost, None),
        observe(
            move |event: On<TapActivate>, disabled: Query<(), With<InteractionDisabled>>, mut commands: Commands| {
                if !disabled.contains(event.entity) {
                    commands.entity(event.entity).insert(InteractionDisabled);
                    commands.trigger(load(owner, Some(event.entity), album.clone(), offset));
                }
            },
        ),
    )
}

fn track_button(track: &MusicMeta, index: usize, owner: Entity, icons: &SvgIconsArc) -> impl Bundle + use<> {
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add("ordinary-album-preview-track");
    (
        button,
        hovered,
        tab,
        classes,
        Node {
            width: Val::Percent(100.0),
            min_height: Val::Px(44.0),
            flex_shrink: 0.0,
            padding: UiRect::horizontal(Val::Px(8.0)),
            column_gap: Val::Px(8.0),
            align_items: AlignItems::Center,
            border_radius: BorderRadius::all(Val::Px(8.0)),
            ..default()
        },
        children![
            ds::button_icon(icons.play()),
            (
                Text::new(track.title.clone()),
                ui_widget::ui_text_font(14.0),
                Node {
                    flex_grow: 1.0,
                    min_width: Val::ZERO,
                    ..default()
                }
            ),
            (
                Text::new(format!("{:0>5}", format_time_ms(track.duration_ms.into()))),
                ui_widget::ui_text_font(12.0),
                ThemeTextColor(tokens::TEXT_MUTED)
            ),
        ],
        observe(
            move |event: On<TapActivate>,
                  tracks: Query<&PreviewTracks>,
                  cache: Option<Res<PlayerStateCache>>,
                  mut commands: Commands| {
                let Ok(preview) = tracks.get(owner) else { return };
                let Some(track) = preview.items.get(index) else { return };
                let album = &preview.album.release;
                play_selection(
                    &mut commands,
                    cache.as_deref(),
                    track,
                    preview.items.iter().map(|item| item.id.clone()).collect(),
                    CatalogSource {
                        catalog: album.catalog.clone(),
                        name: album.album_name.clone(),
                        kind: DetailKind::Album {
                            album_artist: Some(album.album_artist.clone()),
                        },
                    },
                );
                commands.trigger(RequestClose { source: event.entity });
            },
        ),
    )
}

//! Local complete files. Each action keeps the observation shown on its row.
use super::super::{library, settings};
use super::{catalog_back, catalog_header, catalog_heading, catalog_title, catalog_workspace};
use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    router_setup::{PageArgs, PageNavigationState},
    ui::{
        catalog_refresh::{
            self, CatalogBrowserRecovery, CatalogQueryState, CatalogResults, RefreshCatalogView, RetryCatalogWindow,
        },
        layout::ShellScrollEnd,
        observer::cache_actions,
        player_state_cache::PlayerStateCache,
        viewport::{ViewportSize, ViewportWidthLayout},
        widget::{
            empty_state::catalog_empty,
            music_detail_dialog::{format_file_size, open_cached_detail},
        },
    },
};
use bevy::{
    ecs::world::CommandQueue,
    picking::Pickable,
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use bevy_flair::prelude::ClassList;
use fluent_bundle::FluentArgs;
use lianyin_share::structs::invoke::{
    CachedAudio, DeleteMusicResourceFileInvoke, GetAudioCachePageInvoke, GetAudioCachePageReturn, InvokeSenderTrait,
    ResourceFileDeleteOutcome, SaveToLibraryInvoke,
};
use ui_widget::{
    ShowToast, TapActivate,
    design_system::{self as ds, ButtonKind},
    focus,
};

const LIMIT: u32 = 20;

#[derive(Component)]
struct Summary {
    page: Entity,
    dirty: bool,
    loading: bool,
}

pub(in crate::ui::view) fn summary(page: Entity) -> impl Bundle {
    (
        Summary {
            page,
            dirty: true,
            loading: false,
        },
        Text::default(),
        Pickable::IGNORE,
        Node {
            width: percent(50),
            max_width: px(240),
            ..default()
        },
        ClassList::new("ordinary-library-caption"),
        TextLayout::new(Justify::Right, bevy::text::LineBreak::WordOrCharacter),
    )
}

pub(crate) fn install_summaries(app: &mut App) {
    app.add_observer(
        |_: On<crate::ui::ui_event::CatalogScopeChanged>, mut summaries: Query<&mut Summary>| {
            for mut summary in &mut summaries {
                summary.dirty = true;
            }
        },
    )
    .add_observer(
        |ev: On<crate::ui::ui_event::MusicMetadataUpdated>, mut summaries: Query<&mut Summary>| {
            if ev.0.is_empty() || ev.0.covers_only {
                return;
            }
            for mut summary in &mut summaries {
                summary.dirty = true;
            }
        },
    )
    .add_systems(Update, refresh_summaries);
}

fn refresh_summaries(
    nav: Option<Res<PageNavigationState>>,
    viewport: Option<Res<ViewportSize>>,
    mut summaries: Query<(Entity, &mut Summary)>,
    mut commands: Commands,
) {
    let Some(nav) = nav else { return };
    if summaries.is_empty() {
        return;
    }
    let active_page = nav
        .current()
        .filter(|page| {
            page.route_id != crate::router_setup::R_LIBRARY
                || (page.params.raw("view").is_none()
                    && viewport.as_deref().is_some_and(|width| *width < ViewportSize::Medium))
        })
        .and_then(|page| page.instance());
    for (entity, mut summary) in &mut summaries {
        if active_page != Some(summary.page) {
            if !summary.dirty {
                summary.dirty = true;
            }
            continue;
        }
        if !summary.dirty || summary.loading {
            continue;
        }
        summary.dirty = false;
        summary.loading = true;
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let result = ivk
                .get_audio_cache_page(GetAudioCachePageInvoke { offset: 0, limit: 1 })
                .await;
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| {
                let Some(mut summary) = world.get_mut::<Summary>(entity) else {
                    return;
                };
                summary.loading = false;
                if summary.dirty {
                    return;
                }
                let caption = result
                    .map(|result| summary_text(world.resource::<I18n>(), &result))
                    .unwrap_or_default();
                super::set_catalog_text(world, entity, caption);
            });
            Ok(queue)
        }));
    }
}

fn summary_text(i18n: &I18n, result: &GetAudioCachePageReturn) -> String {
    let mut args = FluentArgs::new();
    args.set("count", i64::from(result.total));
    let count = i18n.t_args("audio-cache-count", &args);
    if result.total_bytes > 0 || result.total == 0 {
        super::release_subtitle(&count, &format_file_size(result.total_bytes))
    } else {
        count
    }
}

#[derive(Component)]
struct CachePage {
    toolbar: Entity,
    scroller: Entity,
    hint: Entity,
    body: Entity,
    count: Entity,
    back: Entity,
    pager: Entity,
    requested: u32,
    displayed: Option<(u32, u32)>,
}

#[derive(Component)]
struct CacheRow {
    path: Entity,
    page: Entity,
    item: CachedAudio,
    menu: Entity,
    save: Entity,
    confirmation: Entity,
}

pub(crate) fn build(world: &mut World, parent: Entity, _: &PageArgs) -> Entity {
    mount(world, parent, false)
}

pub(crate) fn build_settings(world: &mut World, parent: Entity) -> Entity {
    mount(world, parent, true)
}

// Both entries share one query owner. Only the enclosing navigation differs.
fn mount(world: &mut World, parent: Entity, from_settings: bool) -> Entity {
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let mut state = CatalogQueryState::default();
    state.request_refresh();
    let page = world
        .spawn((
            Name::new("audio_cache_page"),
            ChildOf(parent),
            catalog_workspace(),
            state,
            CatalogBrowserRecovery,
        ))
        .observe(|ev: On<RefreshCatalogView>, mut commands: Commands| {
            let page = ev.entity;
            commands.queue(move |world: &mut World| request(world, page));
        })
        .observe(|ev: On<RetryCatalogWindow>, mut commands: Commands| {
            let page = ev.entity;
            commands.queue(move |world: &mut World| request(world, page));
        })
        .id();
    let back = if from_settings {
        settings::detail_back(world).unwrap_or(page)
    } else {
        let header = world.spawn((ChildOf(page), catalog_header())).id();
        let back = world.spawn((ChildOf(header), catalog_back(&i18n, &icons))).id();
        world.spawn((
            ChildOf(header),
            catalog_heading(),
            children![catalog_title(i18n.t("settings-data-audio-cache"))],
        ));
        back
    };
    let layout = world
        .spawn((
            ChildOf(page),
            Node {
                flex_grow: 1.,
                min_height: px(0.),
                ..default()
            },
        ))
        .id();
    let insets = if from_settings {
        ViewportWidthLayout(|node, width, size| {
            settings::apply_settings_detail_insets(node, width, size, 16.);
            node.padding.top = px(if size < ViewportSize::Medium { 8. } else { 12. });
        })
    } else {
        library::spawn_sidebar(world, layout, library::CACHE_TAB, &i18n, &icons);
        library::library_content_insets()
    };
    let panel = world
        .spawn((
            ChildOf(layout),
            Node {
                flex_grow: 1.,
                min_width: px(0.),
                flex_direction: FlexDirection::Column,
                ..default()
            },
            insets,
        ))
        .id();
    let toolbar = world
        .spawn((ChildOf(panel), Node::default(), ClassList::new("cache-toolbar")))
        .id();
    let count = world
        .spawn((
            ChildOf(toolbar),
            Text::default(),
            ClassList::new("ordinary-library-caption"),
        ))
        .id();
    let pager = world
        .spawn((
            ChildOf(toolbar),
            Node {
                align_items: AlignItems::Center,
                flex_shrink: 0.,
                ..default()
            },
        ))
        .id();
    let frame = world
        .spawn((ChildOf(panel), CatalogResults, ui_widget::scroll_viewport_frame()))
        .id();
    let scroller = world
        .spawn((
            ChildOf(frame),
            Node {
                width: percent(100.),
                height: percent(100.),
                flex_direction: FlexDirection::Column,
                overflow: Overflow::scroll_y(),
                ..default()
            },
            ShellScrollEnd(16.),
            ui_widget::EnhancedScroll,
            ScrollPosition::default(),
        ))
        .id();
    world.spawn((ChildOf(frame), ui_widget::scrollbar(scroller)));
    let body = world.spawn((ChildOf(scroller), Node::default())).id();
    let hint = world
        .spawn((
            ChildOf(scroller),
            Text::new(i18n.t("audio-cache-retention-hint")),
            TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
            Node {
                display: Display::None,
                ..default()
            },
            ClassList::new("ordinary-library-caption cache-caption"),
        ))
        .id();
    world.entity_mut(page).insert(CachePage {
        toolbar,
        scroller,
        hint,
        body,
        count,
        back,
        pager,
        requested: 0,
        displayed: None,
    });
    page
}

fn active(world: &World, page: Entity) -> bool {
    world
        .get_resource::<PageNavigationState>()
        .and_then(|nav| nav.current()?.instance())
        == Some(page)
}

fn request(world: &mut World, page: Entity) {
    let Some(state) = world.get::<CachePage>(page) else {
        return;
    };
    let offset = state.requested;
    if !active(world, page) {
        if let Some(mut query) = world.get_mut::<CatalogQueryState>(page) {
            query.invalidate_scope();
        }
        return;
    }
    let Some(token) = catalog_refresh::begin(world, page) else {
        return;
    };
    world
        .commands()
        .trigger(catalog_refresh::spawn(token, async move |ivk| {
            let result = ivk
                .get_audio_cache_page(GetAudioCachePageInvoke { offset, limit: LIMIT })
                .await?;
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| {
                if !token.is_current(world) {
                    return;
                }
                // The last file on a page may have been saved or cleared.
                let last = result.total.saturating_sub(1) / LIMIT * LIMIT;
                if offset > last || !active(world, page) {
                    if let Some(mut state) = world.get_mut::<CachePage>(page) {
                        state.requested = offset.min(last);
                        request(world, page);
                    }
                    return;
                }
                present(world, page, offset, result);
            });
            Ok(queue)
        }));
}

fn present(world: &mut World, page: Entity, offset: u32, result: GetAudioCachePageReturn) {
    let Some(mut state) = world.get_mut::<CachePage>(page) else {
        return;
    };
    let (body, count, back, pager) = (state.body, state.count, state.back, state.pager);
    let (scroller, toolbar, hint) = (state.scroller, state.toolbar, state.hint);
    let pages = result.total.div_ceil(LIMIT);
    let previous = state.displayed.replace((offset, pages));
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let empty = result.total == 0;
    if previous.is_none_or(|(_, pages)| (pages == 0) != empty) {
        for entity in [toolbar, hint] {
            world.get_mut::<Node>(entity).unwrap().display = if empty { Display::None } else { Display::Flex };
        }
        world
            .entity_mut(body)
            .insert(ClassList::new(if empty { "" } else { "cache-list" }));
    } else if empty {
        return;
    }
    if !empty {
        super::set_catalog_text(world, count, summary_text(&i18n, &result));
    }
    if previous.is_none_or(|(old, _)| old != offset) {
        catalog_refresh::reset_scroll_viewport(world, scroller);
    }
    if previous != Some((offset, pages)) {
        focus::leave_subtree(world, pager, back);
        world.entity_mut(pager).despawn_children();
        for (target, label, icon) in [
            (offset.checked_sub(LIMIT), "audio-cache-previous", icons.chevron_left()),
            (
                offset.checked_add(LIMIT).filter(|&next| next < result.total),
                "audio-cache-next",
                icons.chevron_right(),
            ),
        ] {
            if pages > 1 && label == "audio-cache-next" {
                world.spawn((
                    ChildOf(pager),
                    Text::new(format!("{} / {pages}", offset / LIMIT + 1)),
                    TextLayout::no_wrap(),
                    ClassList::new("ordinary-library-caption"),
                ));
            }
            let Some(target) = target else { continue };
            world.spawn((
                ChildOf(pager),
                ds::icon_button_root(i18n.t(label), ButtonKind::Ghost),
                Node::default(),
                children![ds::button_icon(icon)],
                observe(move |_: On<TapActivate>, mut commands: Commands| {
                    commands.queue(move |world: &mut World| {
                        if let Some(mut state) = world.get_mut::<CachePage>(page) {
                            state.requested = target;
                            request(world, page);
                        }
                    });
                }),
            ));
        }
    }
    // Preserve open menus, confirmation and keyboard focus on unaffected copies.
    let mut old: Vec<_> = world
        .get::<Children>(body)
        .into_iter()
        .flat_map(Children::iter)
        .collect();
    let mut order = Vec::with_capacity(result.items.len());
    let mut titles = std::collections::HashMap::new();
    for item in &result.items {
        *titles.entry(display_title(item).to_owned()).or_insert(0) += 1;
    }
    for item in result.items {
        let repeated = titles[display_title(&item)] > 1;
        let existing = old.iter().position(|&entity| {
            world.get::<CacheRow>(entity).is_some_and(|row| {
                row.item.file == item.file && row.item.meta == item.meta && row.item.path == item.path
            })
        });
        let entity = match existing {
            Some(index) => old.swap_remove(index),
            None => spawn_row(world, page, item, &i18n),
        };
        if let Some(data) = world.get::<CacheRow>(entity) {
            let path = data.path;
            let display = if repeated { Display::Flex } else { Display::None };
            if let Some(mut node) = world.get_mut::<Node>(path)
                && node.display != display
            {
                node.display = display;
            }
        }
        order.push(entity);
    }
    if old.is_empty()
        && world
            .get::<Children>(body)
            .is_some_and(|children| children.iter().eq(order.iter().copied()))
    {
        return;
    }
    for entity in old {
        let destination = world
            .get::<Children>(body)
            .and_then(|children| children.iter().position(|row| row == entity))
            .and_then(|index| order.get(index).or_else(|| order.last()))
            .and_then(|row| world.get::<CacheRow>(*row))
            .and_then(|row| world.get::<ds::Popup>(row.menu))
            .map_or(back, |menu| menu.trigger);
        // A save can retire the opener while the file detail stays mounted.
        if let Some(trigger) = world
            .get::<CacheRow>(entity)
            .and_then(|row| world.get::<ds::Popup>(row.menu))
            .map(|menu| menu.trigger)
        {
            for mut modal in world.query::<&mut ds::DismissibleModal>().iter_mut(world) {
                if modal.return_focus == trigger {
                    modal.return_focus = destination;
                }
            }
        }
        focus::leave_subtree(world, entity, destination);
        world.despawn(entity);
    }
    if order.is_empty() {
        world.spawn((
            ChildOf(body),
            catalog_empty(i18n.t("audio-cache-empty"), i18n.t("audio-cache-empty-hint")),
        ));
    } else {
        world.entity_mut(body).replace_children(&order);
    }
}

fn display_title(item: &CachedAudio) -> &str {
    if item.meta.title.is_empty() {
        &item.meta.file_name
    } else {
        &item.meta.title
    }
}

fn spawn_row(world: &mut World, page: Entity, item: CachedAudio, i18n: &I18n) -> Entity {
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let row = world
        .spawn((
            Name::new("audio_cache_file"),
            Node::default(),
            ClassList::new("cache-entry"),
        ))
        .id();
    let line = world
        .spawn((ChildOf(row), Node::default(), ClassList::new("cache-file")))
        .id();
    let meta = &item.meta;
    let artist = if !meta.artist_credit.display.is_empty() {
        meta.artist_credit.display.clone()
    } else if !meta.artists.is_empty() {
        meta.artists.join(" / ")
    } else if !meta.artist.is_empty() {
        meta.artist.clone()
    } else {
        i18n.t("library-unknown-artist")
    };
    let size = format_file_size(item.file.observation.file_version.size);
    let extension = std::path::Path::new(if meta.file_name.is_empty() {
        &item.path
    } else {
        &meta.file_name
    })
    .extension()
    .and_then(|ext| ext.to_str())
    .unwrap_or_default();
    let format = super::release_subtitle(&extension.to_ascii_uppercase(), &meta.quality);
    let summary = super::release_subtitle(&format, &size);
    let title = display_title(&item);
    let path = world
        .spawn((
            ChildOf(row),
            Text::new(if item.path.is_empty() {
                &meta.file_name
            } else {
                &item.path
            }),
            TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
            ClassList::new("ordinary-library-caption"),
            Pickable::IGNORE,
        ))
        .id();
    let (button, hovered, tab, mut classes, accessibility) = ds::icon_button_root(title.to_owned(), ButtonKind::Ghost);
    classes.remove("icon-button");
    classes.add("cache-file-play");
    world.spawn((
        ChildOf(line),
        cache_actions::FilePlayButton(true),
        InteractionDisabled,
        button,
        hovered,
        tab,
        classes,
        accessibility,
        Node::default(),
        children![
            (
                Node::default(),
                ClassList::new("cache-art"),
                Pickable::IGNORE,
                children![
                    super::preview::cover(
                        meta.cover_hash.clone(),
                        super::preview::square(percent(100.)),
                        icons.music()
                    ),
                    (
                        Node::default(),
                        ClassList::new("cache-play-mark"),
                        Pickable::IGNORE,
                        children![(
                            icons.play_filled(),
                            super::icon_size(10.),
                            TextColor(Color::WHITE),
                            Pickable::IGNORE
                        )]
                    )
                ]
            ),
            (
                Node::default(),
                ClassList::new("ordinary-library-source-copy"),
                Pickable::IGNORE,
                children![
                    (
                        Text::new(title),
                        TextLayout::no_wrap(),
                        ClassList::new("ordinary-library-source-title"),
                        Pickable::IGNORE
                    ),
                    (
                        Text::new(artist),
                        TextLayout::no_wrap(),
                        ClassList::new("ordinary-library-caption"),
                        Pickable::IGNORE
                    )
                ]
            ),
            (
                Text::new(summary),
                TextLayout::no_wrap(),
                ClassList::new("ordinary-library-caption cache-meta"),
                Pickable::IGNORE
            )
        ],
        observe(
            move |_: On<TapActivate>,
                  rows: Query<&CacheRow>,
                  cache: Option<Res<PlayerStateCache>>,
                  i18n: Res<I18n>,
                  mut commands: Commands| {
                if let Ok(data) = rows.get(row) {
                    cache_actions::play(
                        &mut commands,
                        cache.as_deref(),
                        &i18n,
                        lianyin_share::structs::invoke::ResourceFileTarget::Cache(data.item.file.clone()),
                        data.item.meta.clone(),
                    );
                }
            },
        ),
    ));
    let actions = world
        .spawn((
            ChildOf(line),
            Node {
                align_items: AlignItems::Center,
                justify_content: JustifyContent::FlexEnd,
                flex_shrink: 0.,
                column_gap: Val::Px(4.),
                ..default()
            },
        ))
        .id();
    let (button, hovered, tab, mut classes, accessibility) =
        ds::icon_button_root(i18n.t("audio-cache-save"), ButtonKind::Ghost);
    classes.remove("icon-button");
    classes.add("cache-save");
    let save = world
        .spawn((
            ChildOf(actions),
            Name::new("audio_cache_save"),
            button,
            hovered,
            tab,
            classes,
            accessibility,
            Node::default(),
            children![
                ds::button_icon(icons.folder_plus()),
                (
                    Text::new(i18n.t("audio-cache-save")),
                    TextLayout::no_wrap(),
                    ClassList::new("button-label cache-save-wide"),
                    Pickable::IGNORE
                ),
                (
                    Text::new(i18n.t("audio-cache-save-short")),
                    TextLayout::no_wrap(),
                    ClassList::new("button-label cache-save-compact"),
                    Pickable::IGNORE
                )
            ],
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| submit(world, row, Action::Save));
            }),
        ))
        .id();
    let detail = i18n.t("music-detail-title");
    let clear = i18n.t("audio-cache-clear");
    let menu = world.spawn((ChildOf(actions), ds::compact_action_menu(i18n.t("player-more"), icons.more(), bsn_list! {
        @ds::menu_item(bsn_list! { @ds::label(detail, false) ClassList::new("button-label") })
            on(move |_: On<Activate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| {
                    let Some(data) = world.get::<CacheRow>(row) else {return};
                    let Some(menu) = world.get::<ds::Popup>(data.menu) else {return};
                    let (trigger, item) = (menu.trigger, data.item.clone());
                    open_cached_detail(world, trigger, item);
                });
            })
        --
        @ds::menu_item(bsn_list! { @ds::label(clear, false) ClassList::new("button-label") }) ClassList::new("menu-item button-danger")
            on(move |_: On<Activate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| confirm(world, row));
            })
    }))).id();
    let confirmation = world
        .spawn((
            ChildOf(row),
            Node {
                display: Display::None,
                ..default()
            },
            ClassList::new("ordinary-track-file-confirmation"),
        ))
        .id();
    world.entity_mut(row).insert(CacheRow {
        path,
        page,
        item,
        menu,
        save,
        confirmation,
    });
    row
}

fn dismiss(world: &mut World, row: Entity) {
    let Some(data) = world.get::<CacheRow>(row) else { return };
    let Some(menu) = world.get::<ds::Popup>(data.menu) else {
        return;
    };
    let host = data.confirmation;
    let trigger = menu.trigger;
    focus::set_display(world, host, Display::None, trigger);
    world.entity_mut(host).despawn_children();
}

fn confirm(world: &mut World, row: Entity) {
    let Some(data) = world.get::<CacheRow>(row) else { return };
    if world.get::<InteractionDisabled>(data.save).is_some() || !active(world, data.page) {
        return;
    }
    let host = data.confirmation;
    let save = data.save;
    let i18n = world.resource::<I18n>().clone();
    focus::set_display(world, host, Display::Flex, save);
    world.entity_mut(host).despawn_children().insert(children![
        (
            Text::new(i18n.t("music-detail-cache-clear-confirm")),
            ClassList::new("ordinary-track-confirmation-copy")
        ),
        (
            Node::default(),
            ClassList::new("ordinary-track-confirmation-actions"),
            children![
                (
                    ds::labelled_button(i18n.t("audio-cache-clear"), ButtonKind::Destructive, None),
                    observe(move |ev: On<TapActivate>, mut commands: Commands| {
                        let button = ev.entity;
                        commands.queue(move |world: &mut World| {
                            if world.get_entity(button).is_ok() {
                                submit(world, row, Action::Clear);
                            }
                        });
                    })
                ),
                (
                    ds::labelled_button(i18n.t("cancel"), ButtonKind::Secondary, None),
                    observe(move |_: On<TapActivate>, mut commands: Commands| {
                        commands.queue(move |world: &mut World| dismiss(world, row));
                    })
                )
            ]
        )
    ]);
}

enum Action {
    Save,
    Clear,
}

fn submit(world: &mut World, row: Entity, action: Action) {
    let Some(data) = world.get::<CacheRow>(row) else { return };
    let Some(trigger) = world.get::<ds::Popup>(data.menu).map(|menu| menu.trigger) else {
        return;
    };
    let (page, save, file) = (data.page, data.save, data.item.file.clone());
    if world.get::<InteractionDisabled>(save).is_some() || !active(world, page) {
        return;
    }
    dismiss(world, row);
    world.entity_mut(save).insert(InteractionDisabled);
    world.entity_mut(trigger).insert(InteractionDisabled);
    let finish = move |world: &mut World, refresh: bool| {
        for button in [save, trigger] {
            if let Ok(mut entity) = world.get_entity_mut(button) {
                entity.remove::<InteractionDisabled>();
            }
        }
        if refresh {
            request(world, page);
        }
    };
    let task = match action {
        Action::Save => cache_actions::save(SaveToLibraryInvoke::Cache(file), move |world, result| {
            finish(world, result.is_some());
            true
        }),
        Action::Clear => AsyncTask::spawn(async move |ivk| {
            use ResourceFileDeleteOutcome::*;
            let outcome = match ivk
                .delete_music_resource_file(DeleteMusicResourceFileInvoke {
                    observation: file.observation,
                })
                .await
            {
                Ok(response) => response.outcome,
                Err(error) => {
                    warn!(%error, "Unable to clear the selected cached file");
                    Failed
                }
            };
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| {
                let key = match outcome {
                    Deleted => "music-detail-delete-deleted",
                    AlreadyMissing => "music-detail-delete-missing",
                    Changed => "music-detail-delete-changed",
                    Busy => "music-detail-delete-busy",
                    Failed => "music-detail-delete-failed",
                };
                let message = world.resource::<I18n>().t(key);
                world.commands().trigger(if matches!(outcome, Deleted) {
                    ShowToast::success(message)
                } else {
                    ShowToast::warning(message)
                });
                finish(world, matches!(outcome, Deleted | AlreadyMissing | Changed));
            });
            Ok(queue)
        }),
    };
    world.commands().trigger(task);
}

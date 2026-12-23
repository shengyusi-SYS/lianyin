//! The ordinary file detail stays mounted across observation and metadata replies.
use super::*;
use crate::ui::observer::cache_actions::{self, FilePlayButton};
use crate::{i18n::I18n, plugin::svg_icon::ResSvgIcons, ui::layout::OrdinarySkinScope};
use bevy::{
    a11y::AccessibilityNode, input_focus::AutoFocus, text::LineBreak, ui::InteractionDisabled, ui_widgets::observe,
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    invoke::{LocalFileAvailability, SourceSortDescriptor},
    music_list::{SortField, SortOrder},
    resource::ResourceRetention,
};
use ui_widget::{
    CollapsibleChevron, CollapsibleContent, CollapsibleHeader, CollapsiblePanel, Select, SelectOption, SelectOptions,
    SelectProps, design_system::ButtonKind,
};

use super::super::pooled_card_grid::{CachedCardCoverOnly, PooledCardCover, PooledCardCoverFallback};

#[derive(Clone, Copy)]
pub(super) struct MusicDetailView {
    pub(super) close: Entity,
    pub(super) positions: Entity,
    pub(super) position_body: Entity,
    pub(super) cover: Entity,
    pub(super) cover_fallback: Entity,
    pub(super) fetch: Entity,
    title: Entity,
    credits: Entity,
    sections: Entity,
    track_info: Entity,
    track_facts: Entity,
    track_credits: Entity,
    more: Entity,
    more_facts: Entity,
    more_notes: Entity,
    pub(super) retry: Entity,
    file_info: Entity,
    file_count: Entity,
    file_actions: Entity,
    file_location: Entity,
    file_source: Entity,
    file_state: Entity,
    missing_parameters: Entity,
    action_error: Entity,
    copy_details: Entity,
    copy_facts: Entity,
    copy_notes: Entity,
    play: Option<Entity>,
    pub(super) cache_entry: bool,
    like: Option<Entity>,
    linked: bool,
    picker: Entity,
    selector: Entity,
    retention: Entity,
    availability: Entity,
    facts: Entity,
    loading: Entity,
    error: Entity,
    file_play: Option<Entity>,
    save: Entity,
    refresh: Entity,
    refresh_label: Entity,
    pub(super) delete: Entity,
    pub(super) confirmation: Entity,
}

pub(super) fn mount(
    world: &mut World,
    layer: Entity,
    opener: Entity,
    row: Option<DetailRow>,
    can_like: bool,
    cache_entry: bool,
) -> Option<(Entity, MusicDetailView)> {
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let title = i18n.t("music-detail-title");
    let close_label = i18n.t("close");
    let close_icon = icons.x();
    let root = match world.spawn_scene(ds::modal(
        "track-file".into(),
        opener,
        bsn_list! { @ds::dialog_shell((), (), ()) },
    )) {
        Ok(root) => root.id(),
        Err(error) => {
            tracing::error!(?error, "could not mount track file details");
            return None;
        }
    };
    let panel = world.get::<ds::ModalParts>(root).expect("track file panel").dialog;
    let shell = world
        .get::<Children>(panel)
        .and_then(|children| children.iter().find_map(|child| world.get::<ds::DialogShell>(child)))
        .cloned()
        .expect("track file slots");
    if let Some(mut accessibility) = world.get_mut::<AccessibilityNode>(panel) {
        accessibility.set_label(title);
    }
    world
        .entity_mut(panel)
        .insert(ClassList::new("dialog ly-standard-dialog ordinary-track-file"));
    world
        .entity_mut(shell.header)
        .insert(ClassList::new("ly-dialog-header ly-standard-dialog-header"));
    world.spawn((
        ChildOf(shell.header),
        Text::new(i18n.t("music-detail-title")),
        ClassList::new("ly-dialog-title"),
    ));
    let close = world
        .spawn((
            ChildOf(shell.header),
            Name::new("track_file_close"),
            Node::default(),
            AutoFocus,
            ds::icon_button_root(close_label, ButtonKind::Ghost),
            children![ds::button_icon(close_icon)],
            observe(|event: On<TapActivate>, mut commands: Commands| {
                commands.trigger(ds::RequestClose { source: event.entity });
            }),
        ))
        .id();
    world.entity_mut(shell.body).insert((
        Name::new("track_file_body"),
        ClassList::new("ly-dialog-body ly-standard-dialog-body ordinary-track-file-body"),
    ));
    ui_widget::focus::set_display(world, shell.footer, Display::None, close);
    let view = mount_content(world, root, shell.body, close, false, row, can_like, cache_entry);
    world.entity_mut(root).insert((
        ChildOf(layer),
        OrdinarySkinScope,
        ClassList::new("barrier ly-standard-dialog-overlay"),
    ));
    Some((root, view))
}

pub(super) fn mount_page(world: &mut World, root: Entity, back: Entity) -> MusicDetailView {
    mount_content(world, root, root, back, true, None, true, false)
}

fn mount_content(
    world: &mut World,
    root: Entity,
    slot: Entity,
    close: Entity,
    linked: bool,
    row: Option<DetailRow>,
    can_like: bool,
    cache_entry: bool,
) -> MusicDetailView {
    let body = world
        .spawn((
            ChildOf(slot),
            Node::default(),
            ClassList::new(if linked {
                "ordinary-track-detail ordinary-track-page"
            } else {
                "ordinary-track-detail ordinary-track-dialog"
            }),
        ))
        .id();
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let identity = world
        .spawn((
            ChildOf(body),
            Name::new("track_file_identity"),
            Node::default(),
            ClassList::new("ordinary-track-identity"),
        ))
        .id();
    let cover = world
        .spawn((
            ChildOf(identity),
            Name::new("track_file_cover"),
            CachedCardCoverOnly,
            ImageNode::default(),
            Node::default(),
            ClassList::new("ordinary-track-cover"),
        ))
        .id();
    let cover_fallback = world
        .spawn((
            ChildOf(cover),
            PooledCardCoverFallback,
            ds::button_icon(icons.disc_3()),
            Visibility::Inherited,
        ))
        .id();
    world.entity_mut(cover).insert(PooledCardCover {
        cover_hash: String::new(),
        entity: cover,
        loaded: true,
        remote_context: None,
    });
    let fetch = artwork::mount(world, root, cover, row.as_ref().and_then(|row| row.2.clone()));
    let copy = world
        .spawn((
            ChildOf(identity),
            Node::default(),
            ClassList::new("ordinary-track-identity-copy"),
        ))
        .id();
    let title = world
        .spawn((
            ChildOf(copy),
            Name::new("track_file_name"),
            Text::default(),
            ClassList::new("ordinary-track-identity-title"),
        ))
        .id();
    let credits = world
        .spawn((
            ChildOf(copy),
            Name::new("track_file_artist"),
            Node::default(),
            ClassList::new("ordinary-track-credits"),
        ))
        .id();

    let has_play = linked || row.is_some() || cache_entry;
    let has_like = can_like && has_play;
    if has_play {
        world
            .get_mut::<ClassList>(identity)
            .expect("track hero classes")
            .add("has-actions");
    }
    let hero_actions = has_play.then(|| {
        world
            .spawn((
                ChildOf(identity),
                Node::default(),
                ClassList::new("ordinary-track-actions"),
            ))
            .id()
    });
    let play = hero_actions.map(|actions| {
        world
            .spawn((
                ChildOf(actions),
                ds::labelled_button(i18n.t("resources-play"), ButtonKind::Primary, Some(icons.play_filled())),
                InteractionDisabled,
                observe(
                    move |event: On<TapActivate>,
                          states: Query<&MusicDetailState>,
                          rows: Query<&crate::ui::widget::pooled_music_list::PooledMusicData>,
                          cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
                          i18n: Res<I18n>,
                          mut commands: Commands| {
                        let Ok(state) = states.get(root) else { return };
                        if !cache_actions::can_play(cache.as_deref()) {
                            return;
                        }
                        if cache_entry {
                            if let Some(file) = state.playback_file()
                                && cache_actions::play(
                                    &mut commands,
                                    cache.as_deref(),
                                    &i18n,
                                    file,
                                    state.detail.display_music().meta.clone(),
                                )
                                && !linked
                            {
                                commands.trigger(ds::RequestClose { source: event.entity });
                            }
                            return;
                        }
                        if let Some(row) = &row {
                            if rows.get(row.0).is_ok_and(|current| row.matches(&current.0)) {
                                commands.trigger(TapActivate { entity: row.0 });
                                commands.trigger(ds::RequestClose { source: event.entity });
                            }
                            return;
                        }
                        let meta = state.detail.display_music().meta.clone();
                        crate::ui::view::songs::play_from_catalog(
                            &mut commands,
                            cache.as_deref(),
                            meta.id.clone(),
                            Some(meta.clone()),
                            vec![meta.id],
                            false,
                            SourceSortDescriptor {
                                field: SortField::Title,
                                order: SortOrder::Asc,
                            },
                        );
                    },
                ),
            ))
            .id()
    });
    let like = hero_actions
        .filter(|_| has_like)
        .map(|actions| world.spawn((ChildOf(actions), super::like::button(&i18n, &icons))).id());
    let loading = notice(world, body, "track_file_loading");
    let error = notice(world, body, "track_file_read_error");
    world
        .entity_mut(error)
        .insert(ClassList::new("ordinary-track-refresh-error"));
    notice_text(world, error, None);
    let retry = world
        .spawn((
            ChildOf(body),
            ds::labelled_button(i18n.t("catalog-detail-retry"), ButtonKind::Secondary, None),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| {
                    if let Some(state) = live_detail(world, root) {
                        let target = detail_target(state);
                        retry_read(world, root, false);
                        action_feedback(world, root, None);
                        start_detail_request(world, root, target, None);
                    }
                });
            }),
        ))
        .id();
    ui_widget::focus::set_display(world, retry, Display::None, close);
    let sections = world
        .spawn((
            ChildOf(body),
            Node::default(),
            ClassList::new("ordinary-track-sections"),
        ))
        .id();
    let (track_info, _) = section(
        world,
        sections,
        i18n.t("music-detail-track-info"),
        "ordinary-track-summary",
    );
    let track_facts = facts_group(world, track_info, "ordinary-track-facts-summary");
    let track_credits = facts_group(world, track_info, "ordinary-track-facts-credits");
    let (more, more_body) = detail_collapsible(
        world,
        track_info,
        &icons,
        "track_more_trigger",
        i18n.t("music-detail-track-more"),
    );
    let more_facts = facts_group(world, more_body, "ordinary-track-facts-detail");
    let more_notes = facts_group(world, more_body, "ordinary-track-facts-long");
    let (file_info, file_header) = section(
        world,
        sections,
        i18n.t("music-detail-file-info"),
        "ordinary-track-sources",
    );
    if cache_entry {
        world.entity_mut(sections).insert_children(0, &[file_info]);
    }
    let (positions, _) = section(
        world,
        body,
        i18n.t("catalog-position-title"),
        "ordinary-track-positions",
    );
    let position_body = world.spawn((ChildOf(positions), positions::column())).id();
    let body = file_info;
    let file_count = notice(world, file_header, "track_file_count");
    let picker = world
        .spawn((ChildOf(body), Node::default(), ClassList::new("ordinary-track-picker")))
        .id();
    let selector = world
        .spawn((
            ChildOf(picker),
            ui_widget::select(
                SelectProps {
                    placeholder: i18n.t("music-detail-file-placeholder"),
                    dropdown_max_height: Some(224.0),
                    chevron: Some(icons.chevron_down().0),
                    ..default()
                },
                (MusicDetailResourceSelect(root), observe(select_music_detail_file)),
            ),
        ))
        .id();
    let mut select_accessibility = accesskit::Node::new(accesskit::Role::ComboBox);
    select_accessibility.set_label(i18n.t("music-detail-file"));
    world
        .entity_mut(selector)
        .insert(AccessibilityNode(select_accessibility));
    world
        .get_mut::<ClassList>(selector)
        .expect("select classes")
        .add("ordinary-track-selector");

    let file_state = world
        .spawn((
            ChildOf(body),
            Node::default(),
            ClassList::new("ordinary-track-file-state"),
        ))
        .id();
    let file_source = notice(world, file_state, "track_file_source");
    world
        .get_mut::<ClassList>(file_source)
        .expect("source class")
        .add("ordinary-track-file-source");
    let availability = notice(world, file_state, "track_file_availability");
    world
        .get_mut::<ClassList>(availability)
        .expect("availability class")
        .add("ordinary-track-availability");
    let retention = notice(world, file_state, "track_file_retention");
    let facts = facts_group(world, body, "ordinary-track-facts-summary");
    let missing_parameters = notice(world, body, "track_file_missing_parameters");
    let file_location = facts_group(world, body, "ordinary-track-facts-long ordinary-track-location");
    let (copy_details, copy_body) = detail_collapsible(
        world,
        body,
        &icons,
        "track_file_copy_trigger",
        i18n.t("music-detail-copy-info"),
    );
    let copy_facts = facts_group(world, copy_body, "ordinary-track-facts-detail");
    let copy_notes = facts_group(world, copy_body, "ordinary-track-facts-long");
    let actions = world
        .spawn((
            ChildOf(body),
            Node::default(),
            ClassList::new("ordinary-track-file-actions"),
        ))
        .id();
    let file_play = (!cache_entry).then(|| {
        world
            .spawn((
                ChildOf(actions),
                Name::new("track_file_play"),
                ds::labelled_button(i18n.t("music-detail-play-file"), ButtonKind::Secondary, None),
                observe(
                    move |event: On<TapActivate>,
                          states: Query<&MusicDetailState>,
                          cache: Option<Res<crate::ui::player_state_cache::PlayerStateCache>>,
                          i18n: Res<I18n>,
                          mut commands: Commands| {
                        let Ok(state) = states.get(root) else {
                            return;
                        };
                        let Some(target) = state.playback_file() else { return };
                        if cache_actions::play(
                            &mut commands,
                            cache.as_deref(),
                            &i18n,
                            target,
                            state.detail.display_music().meta.clone(),
                        ) && !linked
                        {
                            commands.trigger(ds::RequestClose { source: event.entity });
                        }
                    },
                ),
            ))
            .id()
    });
    let save = world
        .spawn((
            ChildOf(actions),
            Name::new("track_file_save"),
            SaveMusicDetail(root),
            ds::labelled_button(i18n.t("audio-cache-save"), ButtonKind::Secondary, None),
        ))
        .id();
    let (button, hovered, tab, classes) = ds::button_root(ButtonKind::Secondary);
    let refresh = world
        .spawn((
            ChildOf(actions),
            Name::new("track_file_refresh"),
            InteractionDisabled,
            Node::default(),
            button,
            hovered,
            tab,
            classes,
            RefreshMusicDetail(root),
            children![ds::button_icon(icons.refresh_cw())],
        ))
        .id();
    let refresh_label = world
        .spawn((ChildOf(refresh), ds::button_label(i18n.t("music-detail-refresh"))))
        .id();
    let delete = world
        .spawn((
            ChildOf(actions),
            Name::new("track_file_delete"),
            InteractionDisabled,
            ds::labelled_button(i18n.t("music-detail-delete-file"), ButtonKind::Ghost, None),
            DeleteMusicDetail(root),
        ))
        .id();
    let action_error = notice(world, body, "track_file_refresh_error");
    world
        .entity_mut(action_error)
        .insert(ClassList::new("ordinary-track-refresh-error"));
    notice_text(world, action_error, None);
    let confirmation = world
        .spawn((
            ChildOf(body),
            Name::new("track_file_confirmation"),
            Node::default(),
            ClassList::new("ordinary-track-file-confirmation"),
        ))
        .id();
    ui_widget::focus::set_display(world, confirmation, Display::None, close);

    MusicDetailView {
        positions,
        position_body,
        close,
        cover,
        cover_fallback,
        fetch,
        title,
        credits,
        sections,
        track_info,
        track_facts,
        track_credits,
        more,
        more_facts,
        more_notes,
        retry,
        file_info,
        file_count,
        file_actions: actions,
        file_location,
        file_source,
        file_state,
        missing_parameters,
        action_error,
        copy_details,
        copy_facts,
        copy_notes,
        play,
        cache_entry,
        like,
        linked,
        picker,
        selector,
        retention,
        availability,
        facts,
        loading,
        error,
        file_play,
        save,
        refresh,
        refresh_label,
        delete,
        confirmation,
    }
}

fn section(world: &mut World, parent: Entity, title: String, kind: &'static str) -> (Entity, Entity) {
    let mut classes = ClassList::new("ordinary-track-section");
    classes.add(kind);
    let section = world.spawn((ChildOf(parent), Node::default(), classes)).id();
    let header = world
        .spawn((
            ChildOf(section),
            Node::default(),
            ClassList::new("ordinary-track-section-header"),
            children![(Text::new(title), ClassList::new("ordinary-track-section-title"))],
        ))
        .id();
    (section, header)
}

pub(super) fn detail_collapsible(
    world: &mut World,
    parent: Entity,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
    name: &'static str,
    label: String,
) -> (Entity, Entity) {
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add("ordinary-track-parameters-trigger");
    let section = world
        .spawn((
            ChildOf(parent),
            Node::default(),
            ClassList::new("ordinary-track-parameters"),
            CollapsiblePanel { expanded: false },
            children![(
                Name::new(name),
                Node::default(),
                button,
                hovered,
                tab,
                classes,
                CollapsibleHeader,
                children![
                    ds::button_label(label),
                    (
                        CollapsibleChevron,
                        ui_widget::CollapsibleChevronWhenClosed(Rot2::radians(std::f32::consts::PI)),
                        UiTransform::from_rotation(Rot2::radians(std::f32::consts::PI)),
                        ds::button_icon(icons.chevron_up())
                    )
                ],
            )],
        ))
        .id();
    let facts = world
        .spawn((
            ChildOf(section),
            CollapsibleContent,
            Node::default(),
            ClassList::new("ordinary-track-fact-panel"),
        ))
        .id();
    (section, facts)
}

fn facts_group(world: &mut World, parent: Entity, style: &'static str) -> Entity {
    let mut classes = ClassList::new("ordinary-track-facts");
    for class in style.split_ascii_whitespace() {
        classes.add(class);
    }
    world.spawn((ChildOf(parent), Node::default(), classes)).id()
}

fn notice(world: &mut World, body: Entity, name: &'static str) -> Entity {
    world
        .spawn((
            ChildOf(body),
            Name::new(name),
            Text::default(),
            ClassList::new("ordinary-track-notice"),
        ))
        .id()
}

fn text(world: &mut World, entity: Entity, value: String) {
    let mut current = world.get_mut::<Text>(entity).expect("track file text");
    if current.0 != value {
        current.0 = value;
    }
}

fn notice_text(world: &mut World, entity: Entity, value: Option<String>) {
    let display = if value.is_some() { Display::Flex } else { Display::None };
    let mut node = world.get_mut::<Node>(entity).expect("track file notice");
    if node.display != display {
        node.display = display;
    }
    text(world, entity, value.unwrap_or_default());
}

pub(super) fn set_disabled(world: &mut World, entity: Entity, disabled: bool) {
    if world.get::<InteractionDisabled>(entity).is_some() != disabled {
        if disabled {
            world.entity_mut(entity).insert(InteractionDisabled);
        } else {
            world.entity_mut(entity).remove::<InteractionDisabled>();
        }
    }
}

pub(super) fn sync_controls(world: &mut World, root: Entity) {
    let Some(state) = live_detail(world, root) else { return };
    let view = state.view;
    let refresh = can_refresh_detail(state);
    let busy = state.busy;
    let can_delete = !busy && state.detail.selected_file().is_some();
    let selected = state.detail.selected_file();
    let cached = selected.is_some_and(|f| f.retention == ResourceRetention::Cache);
    let existing = selected.is_some_and(|f| matches!(f.save_to_library, Some(SaveToLibraryInvoke::Existing { .. })));
    let can_save = state
        .detail
        .selected_file()
        .is_some_and(|file| file.save_to_library.is_some());
    let initial_read = busy && state.generation == 0;
    let can_play_file = state.playback_file().is_some();
    let can_play = if view.cache_entry {
        can_play_file
    } else {
        state.detail.catalog_music_id != MusicId::default() && !(busy && state.explicit_file.is_some())
    };
    let allowed = cache_actions::can_play(world.get_resource());
    for (button, eligible) in [(view.play, can_play), (view.file_play, can_play_file)] {
        if let Some(button) = button {
            if world.get::<FilePlayButton>(button) != Some(&FilePlayButton(eligible)) {
                world.entity_mut(button).insert(FilePlayButton(eligible));
            }
            set_disabled(world, button, !allowed || !eligible);
        }
    }
    let i18n = world.resource::<I18n>().clone();
    text(
        world,
        view.refresh_label,
        i18n.t(if busy {
            "music-detail-refreshing"
        } else {
            "music-detail-refresh"
        }),
    );
    notice_text(world, view.loading, initial_read.then(|| i18n.t("loading")));
    ui_widget::focus::set_display(
        world,
        view.save,
        if can_save { Display::Flex } else { Display::None },
        view.refresh,
    );
    for (button, key) in [
        (
            view.save,
            if existing {
                "music-detail-link-existing"
            } else {
                "audio-cache-save"
            },
        ),
        (
            view.delete,
            if cached {
                "audio-cache-clear"
            } else {
                "music-detail-delete-file"
            },
        ),
    ] {
        if let Some(label) = world
            .get::<Children>(button)
            .and_then(|children| children.iter().find(|id| world.get::<Text>(*id).is_some()))
        {
            text(world, label, i18n.t(key));
        }
    }
    set_disabled(world, view.save, !can_save || busy);
    set_disabled(world, view.refresh, !refresh);
    set_disabled(world, view.delete, !can_delete);
    set_disabled(world, view.selector, busy);
    positions::sync_controls(world, root, busy);
    artwork::sync(world, root);
}

pub(super) fn render(world: &mut World, root: Entity) {
    let Some(state) = live_detail(world, root) else { return };
    let view = state.view;
    let file_snapshot_known = state.file_snapshot_known;
    let detail = state.detail.clone();
    let i18n = world.resource::<I18n>().clone();
    let catalog = detail.display_music();
    let meta = &catalog.meta;
    text(world, view.title, meta.title.clone());
    render_credits(world, view.credits, meta, view.linked);
    if let Some(like) = view.like {
        super::like::bind(world, like, &detail.catalog_music_id, meta);
    }
    let availability = |status| match status {
        LocalFileAvailability::Missing => Some("music-detail-file-missing"),
        LocalFileAvailability::Unavailable => Some("music-detail-file-unavailable"),
        _ => None,
    };
    let source_label = |file: &lianyin_share::structs::invoke::LocalMusicFile| {
        file.library_name
            .as_ref()
            .filter(|name| !name.is_empty())
            .cloned()
            .unwrap_or_else(|| {
                i18n.t(if file.retention == ResourceRetention::Cache {
                    "music-detail-retention-cache"
                } else {
                    "music-detail-local-file"
                })
            })
    };
    let sources: Vec<_> = detail.resources.iter().map(source_label).collect();
    // Only the selected copy carries decoded metadata. Use the observed
    // size and path extension for stable labels across selection changes.
    let descriptors: Vec<_> = detail
        .resources
        .iter()
        .map(|file| {
            let extension = std::path::Path::new(&file.local_path)
                .extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_uppercase);
            let size = file.observation.file_version.size;
            extension
                .into_iter()
                .chain((size > 0).then(|| format_file_size(size)))
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .collect();
    let mut source_counts = std::collections::HashMap::new();
    let mut descriptor_counts = std::collections::HashMap::new();
    for pair in sources.iter().zip(&descriptors) {
        *source_counts.entry(pair.0).or_insert(0usize) += 1;
        *descriptor_counts.entry(pair).or_insert(0usize) += 1;
    }
    let options = detail
        .resources
        .iter()
        .zip(sources.iter().zip(&descriptors))
        .map(|(file, (source, descriptor))| {
            let mut label = source.clone();
            if source_counts[source] > 1 {
                label.push_str(" · ");
                label.push_str(
                    if !descriptor.is_empty() && descriptor_counts[&(source, descriptor)] == 1 {
                        descriptor
                    } else {
                        &file.local_path
                    },
                );
            }
            if let Some(key) = availability(file.availability) {
                label.push_str(" · ");
                label.push_str(&i18n.t(key));
            }
            SelectOption::new(file.observation.instance_id.to_string(), label)
        })
        .collect::<Vec<_>>();
    let mut current = world
        .get_mut::<SelectOptions>(view.selector)
        .expect("track file selector choices");
    if current.0 != options {
        current.0 = options;
    }
    let mut control = world.get_mut::<Select>(view.selector).expect("track file selector");
    let selected = detail.selected_resource.map(|id| id.to_string());
    if control.selected != selected {
        control.selected = selected;
    }
    ui_widget::focus::set_display(
        world,
        view.picker,
        if detail.resources.len() > 1 {
            Display::Flex
        } else {
            Display::None
        },
        view.close,
    );
    let count = detail.resources.len();
    let count_label = (count > 1).then(|| {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", count as u32);
        i18n.t_args("music-detail-file-count", &args)
    });
    notice_text(world, view.file_count, count_label);

    let file = detail.selected_file();
    let no_local_copies = count == 0 && file_snapshot_known && detail.catalog_music_id != MusicId::default();
    let retention = file.map(|file| {
        i18n.t(match file.retention {
            ResourceRetention::Cache => "music-detail-retention-cache",
            _ => "music-detail-retention-long-term",
        })
    });
    notice_text(world, view.file_source, file.map(source_label));
    notice_text(world, view.retention, retention);
    notice_text(
        world,
        view.availability,
        file.map(|file| match file.availability {
            LocalFileAvailability::Unknown => "music-detail-file-unknown",
            LocalFileAvailability::Available => "music-detail-file-available",
            LocalFileAvailability::Missing => "music-detail-file-missing",
            LocalFileAvailability::Unavailable => "music-detail-file-unavailable",
        })
        .or(no_local_copies.then_some("music-detail-file-none"))
        .or((count > 0).then_some("music-detail-file-placeholder"))
        .map(|key| i18n.t(key)),
    );
    let is_missing = file.is_some_and(|file| file.availability == LocalFileAvailability::Missing);
    let mut availability_style = world
        .get_mut::<ClassList>(view.availability)
        .expect("availability classes");
    if availability_style.contains("is-missing") != is_missing {
        if is_missing {
            availability_style.add("is-missing");
        } else {
            availability_style.remove("is-missing");
        }
    }
    let mut state_node = world.get_mut::<Node>(view.file_state).expect("file state node");
    let state_display = if count > 0 || no_local_copies {
        Display::Flex
    } else {
        Display::None
    };
    if state_node.display != state_display {
        state_node.display = state_display;
    }

    let mut summary = Vec::new();
    if let Some(origin) = world.get::<super::PlayedFrom>(root) {
        let mut source = i18n.t(origin.label);
        // Only the host snapshot describes playback. The file selector can
        // point at a different local copy, including for a remote stream.
        if !origin.quality.is_empty() {
            source.push_str(" · ");
            source.push_str(&origin.quality);
        }
        summary.push(("music-detail-played-from", source));
    }
    let mut credits = Vec::new();
    let mut further = Vec::new();
    let mut notes = Vec::new();
    for (key, value) in catalog_facts(catalog) {
        match key {
            "music-detail-duration" | "music-detail-year" | "music-detail-genre" => &mut summary,
            "music-detail-album-artist" | "music-detail-composer" | "music-detail-lyricist" => &mut credits,
            _ if is_note(key) => &mut notes,
            _ => &mut further,
        }
        .push((key, value));
    }
    let has_summary = render_facts(world, view.track_facts, summary, &i18n, Display::Grid);
    let has_credits = render_facts(world, view.track_credits, credits, &i18n, Display::Flex);
    let has_more = render_facts(world, view.more_facts, further, &i18n, Display::Flex)
        | render_facts(world, view.more_notes, notes, &i18n, Display::Flex);
    let has_audio = render_facts(
        world,
        view.facts,
        file.map_or_else(Vec::new, |_| audio_facts(&detail.music)),
        &i18n,
        Display::Grid,
    );
    let mut locations = Vec::new();
    if let Some(file) = file {
        if let Some(origin) = &file.cache_origin {
            locations.push((
                "audio-retention-source",
                origin
                    .source_library
                    .clone()
                    .unwrap_or_else(|| i18n.t("audio-retention-default")),
            ));
            locations.push((
                "library-playback-retention",
                crate::ui::widget::audio_retention::label(&i18n, origin.retention),
            ));
        }
        locations.push(("music-detail-path", file.local_path.clone()));
    }
    render_facts(world, view.file_location, locations, &i18n, Display::Flex);
    let copy = file.map_or_else(Vec::new, |_| {
        let mut fields = vec![
            ("music-detail-copy-title", detail.music.meta.title.clone()),
            ("music-detail-copy-artist", artist_names(&detail.music.meta).join(" / ")),
            ("music-detail-copy-album", detail.music.meta.album.clone()),
        ];
        fields.extend(
            catalog_facts(&detail.music)
                .into_iter()
                .filter(|(key, _)| *key != "music-detail-duration"),
        );
        fields
    });
    let (copy_notes, copy_facts) = copy.into_iter().partition(|(key, _)| is_note(key));
    let has_copy = render_facts(world, view.copy_facts, copy_facts, &i18n, Display::Flex)
        | render_facts(world, view.copy_notes, copy_notes, &i18n, Display::Flex);
    notice_text(
        world,
        view.missing_parameters,
        file.filter(|_| !has_audio).map(|_| {
            i18n.t(if has_copy {
                "music-detail-no-parameters"
            } else {
                "music-detail-no-file-facts"
            })
        }),
    );
    for (panel, visible) in [(view.more, has_more), (view.copy_details, has_copy)] {
        ui_widget::focus::set_display(
            world,
            panel,
            if visible { Display::Flex } else { Display::None },
            view.close,
        );
    }
    ui_widget::focus::set_display(
        world,
        view.track_info,
        if has_summary || has_credits || has_more {
            Display::Flex
        } else {
            Display::None
        },
        view.close,
    );
    let files = count > 0 || no_local_copies;
    let single_section = !(files && (has_summary || has_credits || has_more));
    let mut classes = world
        .get_mut::<ClassList>(view.sections)
        .expect("section layout classes");
    if classes.contains("single-section") != single_section {
        if single_section {
            classes.add("single-section");
        } else {
            classes.remove("single-section");
        }
    }
    ui_widget::focus::set_display(
        world,
        view.file_info,
        if files { Display::Flex } else { Display::None },
        view.close,
    );
    ui_widget::focus::set_display(
        world,
        view.file_actions,
        if file.is_some() { Display::Flex } else { Display::None },
        view.close,
    );
    positions::render(world, root);
    sync_controls(world, root);
}

#[derive(Component, PartialEq)]
struct DetailFacts(Vec<(&'static str, String)>);

fn is_note(key: &str) -> bool {
    matches!(
        key,
        "music-detail-alias" | "music-detail-copyright" | "music-detail-comment"
    )
}

fn render_facts(
    world: &mut World,
    parent: Entity,
    fields: Vec<(&'static str, String)>,
    i18n: &I18n,
    layout: Display,
) -> bool {
    let rows = DetailFacts(fields.into_iter().filter(|(_, value)| !value.is_empty()).collect());
    let populated = !rows.0.is_empty();
    let display = if populated { layout } else { Display::None };
    let mut node = world.get_mut::<Node>(parent).expect("track facts node");
    if node.display != display {
        node.display = display;
    }
    if world.get::<DetailFacts>(parent) == Some(&rows) {
        return populated;
    }
    world
        .entity_mut(parent)
        .despawn_children()
        .with_children(|body| {
            for (key, value) in &rows.0 {
                body.spawn((
                    Name::new("track_file_fact_row"),
                    Node::default(),
                    ClassList::new("ordinary-track-fact-row"),
                    children![
                        (Text::new(i18n.t(key)), ClassList::new("ordinary-track-fact-label")),
                        (
                            Text::new(value.clone()),
                            TextLayout::linebreak(LineBreak::WordOrCharacter),
                            ClassList::new("ordinary-track-fact-value")
                        ),
                    ],
                ));
            }
        })
        .insert(rows);
    populated
}

fn artist_names(meta: &MusicMeta) -> Vec<String> {
    if meta.artists.is_empty() {
        (!meta.artist.is_empty())
            .then(|| meta.artist.clone())
            .into_iter()
            .collect()
    } else {
        meta.artists.clone()
    }
}

#[derive(Component, PartialEq)]
struct DetailCredits(Vec<(String, bool)>, String, String);

fn render_credits(world: &mut World, parent: Entity, meta: &MusicMeta, linked: bool) {
    use crate::router_setup::{PageArgs, PageLink, R_ALBUM_DETAIL, R_ARTIST_DETAIL, page_location};
    // Catalog membership follows structured credits when present. A guest
    // mentioned only in a display tag need not have a navigable artist entry.
    let credits = artist_names(meta)
        .into_iter()
        .map(|name| {
            let indexed = meta.artist_credit.members.is_empty()
                || meta.artist_credit.members.iter().any(|member| member.name == name);
            (name, linked && indexed)
        })
        .collect();
    let credits = DetailCredits(credits, meta.album.clone(), meta.album_artist.clone());
    if world.get::<DetailCredits>(parent) == Some(&credits) {
        return;
    }
    let icon = world.resource::<ResSvgIcons>().icons.chevron_right();
    world
        .entity_mut(parent)
        .despawn_children()
        .with_children(|scope| {
            if !credits.0.is_empty() {
                scope
                    .spawn((Node::default(), ClassList::new("ordinary-track-credit-row")))
                    .with_children(|row| {
                        if linked {
                            for (name, indexed) in &credits.0 {
                                if !indexed {
                                    row.spawn(ds::wrapping_label(name.clone(), "ordinary-track-identity-subtitle"));
                                    continue;
                                }
                                row.spawn(credit_link(
                                    name.clone(),
                                    PageLink::push(page_location(
                                        R_ARTIST_DETAIL,
                                        PageArgs::from([("name", name.clone())]),
                                    )),
                                    icon.clone(),
                                ));
                            }
                        } else {
                            row.spawn(ds::wrapping_label(
                                credits
                                    .0
                                    .iter()
                                    .map(|(name, _)| name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" / "),
                                "ordinary-track-identity-subtitle",
                            ));
                        }
                    });
            }
            if !credits.1.is_empty() {
                scope
                    .spawn((Node::default(), ClassList::new("ordinary-track-credit-row")))
                    .with_children(|row| {
                        if linked {
                            row.spawn(credit_link(
                                credits.1.clone(),
                                PageLink::push(page_location(
                                    R_ALBUM_DETAIL,
                                    PageArgs::from([("name", credits.1.clone()), ("album_artist", credits.2.clone())]),
                                )),
                                icon,
                            ));
                        } else {
                            row.spawn(ds::wrapping_label(
                                credits.1.clone(),
                                "ordinary-track-identity-subtitle",
                            ));
                        }
                    });
            }
        })
        .insert(credits);
}

fn credit_link(label: String, link: crate::router_setup::PageLink, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        ds::wrapping_button(label, ButtonKind::Secondary, icon, "ordinary-track-credit-link"),
        link,
    )
}

pub(super) fn retry_read(world: &mut World, root: Entity, failed: bool) {
    let Some(state) = live_detail(world, root) else { return };
    let view = state.view;
    ui_widget::focus::set_display(
        world,
        view.retry,
        if failed { Display::Flex } else { Display::None },
        view.close,
    );
}

pub(super) fn action_feedback(world: &mut World, root: Entity, key: Option<&str>) {
    let Some(state) = live_detail(world, root) else { return };
    let view = state.view;
    let read = key == Some("music-detail-load-failed") && !state.file_snapshot_known;
    let value = key.map(|key| world.resource::<I18n>().t(key));
    if read {
        notice_text(world, view.error, value);
        notice_text(world, view.action_error, None);
    } else {
        notice_text(world, view.error, None);
        notice_text(world, view.action_error, value);
    }
}

pub(super) fn confirm_deletion(world: &mut World, root: Entity, observation: ResourceObservation) {
    let Some(state) = live_detail(world, root) else { return };
    let view = state.view;
    let i18n = world.resource::<I18n>().clone();
    let cached = state
        .detail
        .selected_file()
        .is_some_and(|file| file.retention == ResourceRetention::Cache);
    ui_widget::focus::set_display(world, view.confirmation, Display::Flex, view.delete);
    world.entity_mut(view.confirmation).with_children(|panel| {
        panel.spawn((
            Text::new(i18n.t(if cached {
                "music-detail-cache-clear-confirm"
            } else {
                "music-detail-delete-confirm"
            })),
            ClassList::new("ordinary-track-confirmation-copy"),
        ));
        panel.spawn((
            Node::default(),
            ClassList::new("ordinary-track-confirmation-actions"),
            children![
                (
                    Name::new("track_file_confirm_delete"),
                    ds::labelled_button(
                        i18n.t(if cached {
                            "audio-cache-clear"
                        } else {
                            "music-detail-delete-confirm-action"
                        }),
                        ButtonKind::Destructive,
                        None
                    ),
                    ConfirmResourceDeletion {
                        owner: root,
                        observation
                    },
                ),
                (
                    Name::new("track_file_cancel_delete"),
                    ds::labelled_button(i18n.t("cancel"), ButtonKind::Secondary, None),
                    CancelResourceDeletion(root),
                ),
            ],
        ));
    });
}

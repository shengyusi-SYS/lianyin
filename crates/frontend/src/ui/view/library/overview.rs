//! Narrow library landing. The existing tabs own the category content and reads.

use bevy::{picking::Pickable, prelude::*};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    audio_input::{AudioSource, AudioSourceKind},
    invoke::InvokeSenderTrait,
    library::Library,
    sharing::SharedContentMode,
};
use ui_widget::{ThemeTextColor, tokens};

use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::SvgIconsArc},
    router_setup::{
        PageArgs, PageLink, PageNavigationState, R_AUDIO_CACHE, R_LIBRARY, R_LIBRARY_DETAIL, library_detail_args,
        page_location,
    },
    ui::{layout::ShellScrollEnd, ui_event::AudioSourcesChangedEvent, viewport::ViewportSize},
};

use super::{
    super::{music, resources::SharedRadioCatalog},
    ActiveLibraryTab, LIVE_TAB, RemoteLibraryTabData,
};

#[derive(Component, Copy, Clone, PartialEq, Eq)]
pub(super) enum Section {
    Local,
    Live,
    Favorites,
    Shared,
    Devices,
    Unavailable,
}

#[derive(Component)]
pub(super) enum Layout {
    Content,
    Body,
    FileAdd,
    LiveAdd,
}

#[derive(Component)]
struct PreviewCount(Entity);

#[derive(Component)]
struct DeviceRows;

#[derive(Component)]
pub(super) struct LocationTitle;

#[derive(Component)]
pub(super) struct Overview;

fn location_link(view: &str) -> PageLink {
    PageLink::push(page_location(R_LIBRARY, PageArgs::from([("view", view)])))
}

pub(super) fn spawn(world: &mut World, parent: Entity, layout: Entity, icons: &SvgIconsArc, i18n: &I18n) {
    let root = world
        .spawn((
            ChildOf(parent),
            Overview,
            LivePreviewRead {
                revision: 0,
                dirty: true,
            },
            Name::new("library_location_overview"),
            ShellScrollEnd(24.0),
            ui_widget::EnhancedScroll,
            Node {
                display: Display::None,
                width: percent(100),
                min_height: Val::ZERO,
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                row_gap: px(12),
                padding: UiRect::axes(px(16), px(8)),
                overflow: Overflow::scroll_y(),
                ..default()
            },
        ))
        .id();

    let panels = world
        .spawn((
            ChildOf(root),
            Node {
                display: Display::Grid,
                grid_template_columns: RepeatedGridTrack::flex(2, 1.0),
                width: percent(100),
                max_width: px(560),
                align_self: AlignSelf::Center,
                row_gap: px(12),
                column_gap: px(12),
                flex_shrink: 0.0,
                ..default()
            },
        ))
        .id();
    for (section, label, route) in [
        (Section::Local, "library-location-local", "local"),
        (Section::Live, "library-tab-live", "live"),
        (Section::Favorites, "library-tab-favorites", "favorites"),
        (Section::Shared, "library-location-shared", "shared"),
    ] {
        let (card, heading) =
            music::spawn_preview_panel(world, panels, i18n.t(label), location_link(route), icons, false);
        let wide = matches!(section, Section::Local | Section::Shared);
        if wide {
            let icon = if section == Section::Local {
                icons.hard_drive()
            } else {
                icons.monitor()
            };
            wide_heading(world, card, heading, icon);
        }
        let count = world
            .spawn((
                Text::default(),
                Pickable::IGNORE,
                ui_widget::ui_text_font(11.0),
                ThemeTextColor(tokens::TEXT_MUTED),
                TextLayout::no_wrap(),
            ))
            .id();
        if wide {
            world.entity_mut(heading).insert_children(2, &[count]);
        } else {
            let title = world.get::<Children>(heading).expect("category heading children")[0];
            let caption = world
                .spawn((
                    Pickable::IGNORE,
                    ClassList::new("ordinary-library-overview-caption"),
                    ui_widget::text_clip_node(),
                ))
                .id();
            if let Some(mut node) = world.get_mut::<Node>(title) {
                node.width = Val::Percent(100.);
            }
            world.entity_mut(caption).add_children(&[title, count]);
            world.entity_mut(heading).insert_children(0, &[caption]);
        }
        let mut body = preview_column();
        if wide {
            body.display = Display::Grid;
            body.grid_template_columns = RepeatedGridTrack::flex(2, 1.0);
            body.column_gap = px(8.0);
        }
        world.spawn((
            ChildOf(card),
            section,
            PreviewCount(count),
            Pickable::IGNORE,
            ClassList::new("ordinary-library-overview-previews"),
            body,
        ));
    }
    let (cache, heading) = music::spawn_preview_panel(
        world,
        panels,
        i18n.t("settings-data-audio-cache"),
        PageLink::push(page_location(R_AUDIO_CACHE, PageArgs::new())),
        icons,
        false,
    );
    wide_heading(world, cache, heading, icons.download());
    let summary = world.spawn(music::cache::summary(parent)).id();
    world.entity_mut(heading).insert_children(2, &[summary]);
    let devices = world
        .spawn((
            ChildOf(layout),
            Section::Devices,
            Name::new("library_shared_devices"),
            ShellScrollEnd(24.0),
            ui_widget::EnhancedScroll,
            super::library_content_insets(),
            Node {
                display: Display::None,
                flex_grow: 1.0,
                min_height: Val::ZERO,
                overflow: Overflow::scroll_y(),
                padding: UiRect::axes(px(16), px(8)),
                ..preview_column()
            },
        ))
        .id();
    world.spawn((
        ChildOf(devices),
        DeviceRows,
        ClassList::new("ordinary-library-rows"),
        preview_column(),
    ));
    let unavailable = world
        .spawn((
            ChildOf(layout),
            Section::Unavailable,
            super::library_content_insets(),
            Node {
                display: Display::None,
                flex_grow: 1.0,
                padding: UiRect::all(px(16)),
                ..preview_column()
            },
        ))
        .id();
    super::shared_status::spawn_status(
        world,
        unavailable,
        Text::new(i18n.t("library-shared-device-unavailable")),
        176.0,
    );
}

fn wide_heading(world: &mut World, card: Entity, heading: Entity, icon: bevy_resvg::prelude::UiSvg) {
    world.get_mut::<Node>(card).expect("preview panel node").grid_column = GridPlacement::span(2);
    let icon = world
        .spawn((
            icon,
            Pickable::IGNORE,
            ThemeTextColor(tokens::TEXT_MUTED),
            Node {
                width: px(17),
                height: px(17),
                flex_shrink: 0.0,
                ..default()
            },
        ))
        .id();
    world.entity_mut(heading).insert_children(0, &[icon]);
}

fn preview_column() -> Node {
    Node {
        min_width: Val::ZERO,
        flex_direction: FlexDirection::Column,
        row_gap: px(2),
        ..default()
    }
}

fn section_entity(world: &mut World, section: Section) -> Option<Entity> {
    world
        .query::<(Entity, &Section)>()
        .iter(world)
        .find_map(|(entity, kind)| (*kind == section).then_some(entity))
}

pub(super) fn sync_layout(
    route: Res<PageNavigationState>,
    viewport: Res<ViewportSize>,
    devices: Res<RemoteLibraryTabData>,
    radio: Res<SharedRadioCatalog>,
    i18n: Res<I18n>,
    active: Res<ActiveLibraryTab>,
    mut overview: Query<(&mut Node, Entity), With<Overview>>,
    mut content: Query<(&Layout, &mut Node), (Without<Overview>, Without<Section>)>,
    mut sections: Query<(&Section, &mut Node), (Without<Overview>, Without<Layout>)>,
    mut titles: Query<&mut Text, With<LocationTitle>>,
    mut commands: Commands,
) {
    let Some(page) = route.current().filter(|page| page.route_id == R_LIBRARY) else {
        return;
    };
    let Ok((mut landing, owner)) = overview.single_mut() else {
        return;
    };
    if !landing.is_added()
        && !route.is_changed()
        && !viewport.is_changed()
        && !devices.is_changed()
        && !radio.is_changed()
        && !i18n.is_changed()
        && !active.is_changed()
    {
        return;
    }
    let view = page.params.raw("view");
    let narrow = *viewport < ViewportSize::Medium;
    let show_landing = narrow && view.is_none();
    let show_devices = view == Some("shared");
    let endpoint = super::peer_view(view);
    let remote_name = endpoint.and_then(|id| named_device(&devices, &radio, id));
    let show_unavailable = endpoint.is_some() && remote_name.is_none();
    if show_landing {
        commands.queue(move |world: &mut World| request_live(world, owner));
    }
    set_display(&mut landing, show_landing);
    for (layout, mut node) in &mut content {
        let visible = match layout {
            Layout::Content => !show_landing,
            Layout::Body => !show_devices && !show_unavailable,
            Layout::FileAdd => active.index != LIVE_TAB,
            Layout::LiveAdd => !show_landing && active.index == LIVE_TAB,
        };
        set_display(&mut node, visible);
    }
    for (section, mut node) in &mut sections {
        match *section {
            Section::Devices => set_display(&mut node, show_devices),
            Section::Unavailable => set_display(&mut node, show_unavailable),
            _ => (),
        }
    }
    let title = match view.filter(|view| narrow || matches!(*view, "live" | "shared") || endpoint.is_some()) {
        None => i18n.t("library-title"),
        Some("local") => i18n.t("library-location-local"),
        Some("live") => i18n.t("library-tab-live"),
        Some("favorites") => i18n.t("library-tab-favorites"),
        Some("shared") => i18n.t("library-location-shared"),
        Some(_) => remote_name.unwrap_or_else(|| i18n.t("library-location-shared")),
    };
    if let Ok(mut text) = titles.single_mut()
        && text.as_str() != title
    {
        text.0 = title;
    }
    if devices.is_changed() || radio.is_changed() || landing.is_added() || i18n.is_changed() {
        commands.queue(render_devices);
    }
}

fn set_display(node: &mut Mut<Node>, visible: bool) {
    let display = if visible { Display::Flex } else { Display::None };
    if node.display != display {
        node.display = display;
    }
}

fn set_count(world: &mut World, parent: Entity, i18n: &I18n, count: usize, key: &str) {
    if let Some(&PreviewCount(label)) = world.get::<PreviewCount>(parent) {
        let text = if count == 0 {
            String::new()
        } else {
            music::category_count(i18n, count, key)
        };
        if let Some(mut current) = world.get_mut::<Text>(label) {
            current.set_if_neq(Text::new(text));
        }
    }
}

pub(super) fn render_local(world: &mut World, libraries: &[Library], i18n: &I18n) {
    for (section, empty, favorites) in [
        (Section::Local, "music-index-library-empty", false),
        (Section::Favorites, "library-favorites-empty-title", true),
    ] {
        let Some(parent) = section_entity(world, section) else {
            continue;
        };
        let rows = libraries.iter().filter(|library| {
            library
                .private
                .source
                .as_ref()
                .is_some_and(|source| source.mode == SharedContentMode::Favorited)
                == favorites
        });
        let count = rows.clone().count();
        set_count(world, parent, i18n, count, "library-location-count");
        let rows = rows
            .take(2)
            .map(|library| {
                let link = PageLink::push(page_location(
                    R_LIBRARY_DETAIL,
                    library_detail_args(&library.meta, None),
                ));
                music::PreviewRow::new(
                    library.meta.id.clone(),
                    crate::ui::display_name::library_display_name(i18n, library),
                    None,
                    link,
                    music::PreviewStyle::Link,
                )
            })
            .collect();
        let message = (count == 0).then(|| (i18n.t(empty), ""));
        music::reconcile_preview(world, parent, rows, message);
    }
}

fn named_device(devices: &RemoteLibraryTabData, radio: &SharedRadioCatalog, endpoint: &str) -> Option<String> {
    let lib = devices
        .tabs
        .iter()
        .find(|(id, _, _)| id == endpoint && !devices.confirmed_empty.contains(id));
    let radio = endpoint
        .parse::<lianyin_share::EndpointId>()
        .ok()
        .and_then(|endpoint| radio.peers.get(&endpoint))
        .filter(|peer| !peer.sources.is_empty());
    radio
        .map(|peer| peer.name.clone())
        .or_else(|| lib.map(|(_, name, _)| name.clone()))
}

fn device_rows(world: &mut World) -> Option<Entity> {
    world.query_filtered::<Entity, With<DeviceRows>>().single(world).ok()
}

pub(super) fn focus_device(world: &mut World, endpoint: &str) {
    use bevy::input_focus::{FocusCause, InputFocus};
    let Some(parent) = device_rows(world) else {
        return;
    };
    let location = page_location(R_LIBRARY, PageArgs::from([("view", endpoint)]));
    let target = world.get::<Children>(parent).and_then(|children| {
        children
            .iter()
            .find(|&child| world.get::<PageLink>(child).and_then(PageLink::location) == Some(&location))
    });
    if let Some(target) = target
        && let Some(mut focus) = world.get_resource_mut::<InputFocus>()
    {
        focus.set(target, FocusCause::Navigated);
    }
}

fn render_devices(world: &mut World) {
    let libraries = world.resource::<RemoteLibraryTabData>();
    let radio = world.resource::<SharedRadioCatalog>();
    let i18n = world.resource::<I18n>().clone();
    let (loading, failed) = radio.directory_read_state();
    let mut devices = std::collections::BTreeMap::new();
    for (id, name, libraries_for_peer) in &libraries.tabs {
        if !libraries.confirmed_empty.contains(id) {
            let mut summary = Vec::new();
            summary.push(if libraries_for_peer.is_empty() {
                i18n.t("library-title")
            } else {
                music::category_count(&i18n, libraries_for_peer.len(), "library-location-count")
            });
            if libraries.offline.contains(id) {
                summary.push(i18n.t("library-device-offline"));
            }
            devices.insert(id.clone(), (name.clone(), summary));
        }
    }
    for (id, peer) in radio.peers.iter().filter(|(_, peer)| !peer.sources.is_empty()) {
        let (name, summary) = devices
            .entry(id.to_string())
            .or_insert_with(|| (peer.name.clone(), Vec::new()));
        name.clone_from(&peer.name);
        summary.push(i18n.t("library-tab-live"));
        let offline = i18n.t("library-device-offline");
        if !peer.online && !summary.contains(&offline) {
            summary.push(offline);
        }
    }
    let mut devices: Vec<_> = devices.into_iter().collect();
    devices.sort_by(|(id, (name, _)), (other_id, (other_name, _))| name.cmp(other_name).then(id.cmp(other_id)));
    for (section, limit, style) in [
        (Section::Shared, 2, music::PreviewStyle::Link),
        (Section::Devices, devices.len(), music::PreviewStyle::Device),
    ] {
        let parent = if section == Section::Devices {
            device_rows(world)
        } else {
            section_entity(world, section)
        };
        let Some(parent) = parent else {
            continue;
        };
        set_count(world, parent, &i18n, devices.len(), "library-device-count");
        let rows = devices
            .iter()
            .take(limit)
            .map(|(id, (name, summary))| {
                let summary = (!summary.is_empty()).then(|| summary.join(" · "));
                music::PreviewRow::new(id.clone(), name.clone(), summary, location_link(id), style.clone())
            })
            .collect();
        let message = if !devices.is_empty() || section == Section::Devices {
            None
        } else if loading {
            Some((i18n.t("loading"), ""))
        } else if failed {
            Some((i18n.t("resources-load-failed"), ""))
        } else {
            Some((i18n.t("library-shared-devices-empty"), ""))
        };
        music::reconcile_preview(world, parent, rows, message);
        if section == Section::Devices {
            if let Some(mut classes) = world.get_mut::<ClassList>(parent) {
                if devices.is_empty() {
                    classes.remove("ordinary-library-rows");
                } else {
                    classes.add("ordinary-library-rows");
                }
            }
            use super::{super::resources, shared_status::ReadStatus};
            if failed {
                resources::show_source_read_retry(world, parent, resources::retry_shared_radio);
            } else if devices.is_empty() {
                let (caption, status) = if loading {
                    ("loading", ReadStatus::Loading)
                } else {
                    ("library-shared-devices-empty", ReadStatus::Empty)
                };
                resources::show_source_status(world, parent, caption, status, 176.0);
            }
        }
    }
}

#[derive(Component)]
pub(super) struct LivePreviewRead {
    revision: u64,
    dirty: bool,
}

fn request_live(world: &mut World, owner: Entity) {
    if !ui_widget::focus::is_displayed(world, owner) {
        return;
    }
    let Some(mut read) = world.get_mut::<LivePreviewRead>(owner) else {
        return;
    };
    if !read.dirty {
        return;
    }
    read.dirty = false;
    let revision = read.revision;
    world.trigger(AsyncTask::spawn(move |sender| async move {
        let result = sender.list_audio_sources().await;
        let mut queue = bevy::ecs::world::CommandQueue::default();
        queue.push(move |world: &mut World| {
            if world
                .get::<LivePreviewRead>(owner)
                .is_some_and(|current| current.revision == revision)
            {
                if result.is_err()
                    && let Some(mut read) = world.get_mut::<LivePreviewRead>(owner)
                {
                    read.dirty = true;
                }
                render_live(world, result);
            }
        });
        Ok(queue)
    }));
}

fn render_live(world: &mut World, result: anyhow::Result<Vec<AudioSource>>) {
    let Some(parent) = section_entity(world, Section::Live) else {
        return;
    };
    let i18n = world.resource::<I18n>().clone();
    let (count, summary) = match result {
        Ok(sources) => {
            let mut live = sources
                .into_iter()
                .filter(|source| source.location.kind() == AudioSourceKind::Network);
            match live.next() {
                Some(source) => (1 + live.count(), source.name),
                None => (0, i18n.t("resources-no-saved")),
            }
        }
        Err(_) => (0, i18n.t("resources-load-failed")),
    };
    set_count(world, parent, &i18n, count, "library-live-count");
    music::reconcile_preview(world, parent, Vec::new(), Some((summary, "")));
}

pub(super) fn on_audio_sources_changed(
    _: On<AudioSourcesChangedEvent>,
    mut overviews: Query<(Entity, &mut LivePreviewRead), With<Overview>>,
    mut commands: Commands,
) {
    for (owner, mut read) in &mut overviews {
        read.dirty = true;
        read.revision += 1;
        commands.queue(move |world: &mut World| request_live(world, owner));
    }
}

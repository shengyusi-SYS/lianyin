//! Apply successful Home section snapshots by business identity. Load status and
//! stale-result decisions stay with the existing tasks in the parent module.
use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    library::{Library, LibraryMeta},
    musiclist_display::MusicListDisplayMeta,
    sharing::{AvailabilityState, SharedContentMode},
};

use crate::{
    i18n::I18n,
    plugin::svg_icon::SvgIconsArc,
    ui::{
        source_label::SourceLabel,
        view::library::RemoteLibraryTabData,
        view::musiclists::card::{
            MusiclistCardTarget, home_local_musiclist_card_bundle, patch_home_local_musiclist_card,
        },
        widget::{catalog_preview as preview, lib_item::UiLibraryItem},
    },
};

const LIBRARY_LIMIT: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Component)]
enum LibraryKind {
    Local,
    Subscription,
    Shared,
}

struct PreviewLibrary {
    meta: LibraryMeta,
    endpoint: Option<String>,
    kind: LibraryKind,
    label: Option<SourceLabel>,
    title: String,
    count: String,
}

impl PreviewLibrary {
    fn from_library(lib: &Library, peer: Option<(&str, &str, bool)>, i18n: &I18n) -> Self {
        let subscription = lib
            .private
            .source
            .as_ref()
            .filter(|s| s.mode == SharedContentMode::Favorited);
        let (kind, source, offline) = if let Some((id, name, offline)) = peer {
            (LibraryKind::Shared, Some(SourceLabel::new(id, name)), offline)
        } else if let Some(source) = subscription {
            (
                LibraryKind::Subscription,
                Some(SourceLabel::source(source)),
                source.availability_state == AvailabilityState::SourceOffline,
            )
        } else {
            (LibraryKind::Local, None, false)
        };
        let name = crate::ui::display_name::library_display_name(i18n, lib);
        let label = source.map(|label| label.prefix(format!("{name} · ")));
        let mut count = preview::track_count(i18n, lib.stats.music_count);
        if offline {
            count = format!("{} · {count}", i18n.t("settings-network-offline"));
        }
        Self {
            meta: lib.meta.clone(),
            endpoint: peer.map(|(id, _, _)| id.to_owned()),
            kind,
            label,
            title: name,
            count,
        }
    }

    fn reconcile(self, world: &mut World, container: Entity, icons: &SvgIconsArc) -> Entity {
        let title = self.label.as_ref().map_or(self.title, |l| l.text(world));
        let retained = world.get::<Children>(container).and_then(|rows| {
            rows.iter().find(|&row| {
                world.get::<LibraryKind>(row) == Some(&self.kind)
                    && world
                        .get::<UiLibraryItem>(row)
                        .is_some_and(|item| item.endpoint_id == self.endpoint && item.meta.id == self.meta.id)
            })
        });
        if let Some(row) = retained
            && let Some(&PreviewText(name, count)) = world.get::<PreviewText>(row)
        {
            if let Some(mut item) = world.get_mut::<UiLibraryItem>(row)
                && item.meta != self.meta
            {
                item.meta = self.meta;
            }
            if let Some(label) = self.label
                && world.get::<SourceLabel>(name) != Some(&label)
            {
                world.entity_mut(name).insert(label);
            }
            for (key, text) in [(name, title), (count, self.count)] {
                if let Some(mut value) = world.get_mut::<Text>(key) {
                    value.set_if_neq(Text::new(text));
                }
            }
            return row;
        }
        let icon = match self.kind {
            LibraryKind::Local => icons.folder_open(),
            LibraryKind::Subscription => icons.bookmark(),
            LibraryKind::Shared => icons.monitor(),
        };
        let name = world.spawn(preview::title(title)).id();
        if let Some(label) = self.label {
            world.entity_mut(name).insert(label);
        }
        let name_cell = world
            .spawn((ui_widget::flex_text_clip_node(), Pickable::IGNORE))
            .add_child(name)
            .id();
        let count = world.spawn(preview::count(self.count)).id();
        world
            .spawn((
                ChildOf(container),
                Name::new("lib_item"),
                self.kind,
                PreviewText(name, count),
                UiLibraryItem {
                    meta: self.meta,
                    endpoint_id: self.endpoint,
                },
                preview::row(),
            ))
            .with_child((
                ClassList::new("ordinary-home-media-cover"),
                Node::default(),
                Pickable::IGNORE,
                children![ui_widget::design_system::button_icon(icon)],
            ))
            .add_children(&[name_cell, count])
            .with_child(collection_divider())
            .id()
    }
}

#[derive(Component)]
struct PreviewText(Entity, Entity);

pub(super) fn update_libraries(world: &mut World, container: Entity, libraries: Vec<Library>, i18n: &I18n) {
    let icons = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();
    let local = libraries
        .iter()
        .take(LIBRARY_LIMIT)
        .map(|lib| PreviewLibrary::from_library(lib, None, i18n).reconcile(world, container, &icons))
        .collect();
    append_shared(world, container, local, i18n);
}

// A directory event updates the visible tail without another local or remote query.
pub(super) fn sync_shared_libraries(
    shared: Option<Res<RemoteLibraryTabData>>,
    containers: Query<(Entity, &super::HomeCollectionLoad), With<super::HomeLibraryContainer>>,
    mut commands: Commands,
) {
    if !shared.is_some_and(|data| data.is_changed()) {
        return;
    }
    for (container, state) in &containers {
        if state.status == super::HomeContentLoadStatus::Loading {
            continue;
        }
        commands.queue(move |world: &mut World| {
            if !world.entities().contains(container) {
                return;
            }
            let local: Vec<_> = world
                .get::<Children>(container)
                .into_iter()
                .flat_map(|c| c.iter())
                .filter(|&row| {
                    world
                        .get::<UiLibraryItem>(row)
                        .is_some_and(|item| item.endpoint_id.is_none())
                })
                .collect();
            if local.len() < LIBRARY_LIMIT {
                let i18n = world.resource::<I18n>().clone();
                append_shared(world, container, local, &i18n);
            }
        });
    }
}

fn append_shared(world: &mut World, container: Entity, mut rows: Vec<Entity>, i18n: &I18n) {
    if !crate::local_preview(world)
        && let Some(data) = world.get_resource::<RemoteLibraryTabData>()
    {
        let shared: Vec<_> = data
            .tabs
            .iter()
            .flat_map(|(id, name, libs)| {
                let provider = (id.as_str(), name.as_str(), data.offline.contains(id));
                libs.iter()
                    .map(move |lib| PreviewLibrary::from_library(lib, Some(provider), i18n))
            })
            .take(LIBRARY_LIMIT - rows.len())
            .collect();
        let icons = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();
        rows.extend(shared.into_iter().map(|item| item.reconcile(world, container, &icons)));
    }
    finish_cards(world, container, rows);
}

pub(super) fn update_musiclists(
    world: &mut World,
    container: Entity,
    mut musiclists: Vec<MusicListDisplayMeta>,
    icons: &SvgIconsArc,
    i18n: &I18n,
    owner: Option<&str>,
) {
    let existing: HashMap<_, _> = world
        .get::<Children>(container)
        .into_iter()
        .flat_map(|children| children.iter())
        .filter_map(|entity| {
            world
                .get::<MusiclistCardTarget>(entity)
                .map(|target| (target.0.clone(), entity))
        })
        .collect();
    let mut order = Vec::with_capacity(musiclists.len().min(3));
    if let Some(owner) = owner {
        let liked = format!("{owner}:Favorites");
        if let Some(index) = musiclists.iter().position(|item| item.music_list.id == liked) {
            musiclists[..=index].rotate_right(1);
        }
    }
    for meta in musiclists.into_iter().take(3) {
        let card = if let Some(&entity) = existing.get(&meta.music_list.id) {
            patch_home_local_musiclist_card(world, entity, &meta, i18n, owner);
            entity
        } else {
            world
                .spawn((
                    ChildOf(container),
                    home_local_musiclist_card_bundle(&meta, icons.clone(), i18n, owner),
                ))
                .with_child(collection_divider())
                .id()
        };
        order.push(card);
    }
    finish_cards(world, container, order);
}

fn collection_divider() -> impl Bundle {
    (
        Node::default(),
        ClassList::new("ordinary-home-collection-divider"),
        bevy::picking::Pickable::IGNORE,
    )
}

fn finish_cards(world: &mut World, container: Entity, cards: Vec<Entity>) {
    let previous: Vec<_> = world
        .get::<Children>(container)
        .map(|children| children.iter().collect())
        .unwrap_or_default();
    let desired = cards;
    for (index, row) in desired.iter().enumerate() {
        if let Some(divider) = world
            .get::<Children>(*row)
            .and_then(|children| children.last())
            .copied()
            && let Some(mut node) = world.get_mut::<Node>(divider)
        {
            let display = if index + 1 < desired.len() {
                Display::Flex
            } else {
                Display::None
            };
            if node.display != display {
                node.display = display;
            }
        }
    }
    let retained: HashSet<_> = desired.iter().copied().collect();
    for entity in previous {
        if !retained.contains(&entity) {
            world.entity_mut(entity).despawn();
        }
    }
    if world
        .get::<Children>(container)
        .is_none_or(|children| children.as_ref() != desired.as_slice())
    {
        world.entity_mut(container).replace_children(&desired);
    }
}
